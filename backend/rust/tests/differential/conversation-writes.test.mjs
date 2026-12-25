import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { connect } from "node:net";
import { cp, mkdir, mkdtemp, readdir, readFile, rename, realpath, rm, stat, writeFile, symlink } from "node:fs/promises";
import { existsSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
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
import { http, json } from "../../../../companion/test/e2e/rig.ts";
import { importUpstream } from "../../../../verification/upstream-source.mjs";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const contractBinary = process.env.OMB_RUST_CONTRACT_BIN ?? fileURLToPath(new URL("../../target/contract-fixture/release/omb-backend", import.meta.url));
// Point at the default release binary to run the Claude dispatch scenarios without fixture code.
const dispatchBinary = process.env.OMB_RUST_DISPATCH_BIN ?? contractBinary;
const ownerHeader = "x-openmausbot-desktop-owner";
const LEASE_FILE = "openmausbot-server.lease";
const INBOX_FILE = "place-inbox.json";
const SNAPSHOT = "/api/bots?messages=50";
const DAY = 24 * 60 * 60_000;
const AUTO_ASKS = [
  // A saved command grant: offered on the card, saved by the answer, used by the next identical request.
  { id: "save", tool: "Bash", input: { command: "echo saved fixture" }, respond: { behavior: "allow", rememberCommand: true } },
  { id: "saved", tool: "Bash", input: { command: "echo saved fixture" } },
  { id: "unsaved", tool: "Bash", input: { command: "echo saved  fixture" }, respond: { behavior: "deny", rememberCommand: true }, again: { behavior: "deny" } },
  { id: "sandbox", tool: "Bash", input: { command: "echo saved fixture", dangerouslyDisableSandbox: true }, respond: { behavior: "allow", rememberCommand: true }, again: { behavior: "deny" } },
  // A card that needs explicit approval offers no session grant, whatever the answer asks for.
  { id: "sandbox-always", tool: "Bash", input: { command: "echo saved fixture", dangerouslyDisableSandbox: true }, respond: { behavior: "allow", always: true } },
  // The safety floor, met by commands the person saved.
  { id: "save-floor", tool: "Bash", input: { command: "rm -rf /" }, respond: { behavior: "allow", rememberCommand: true } },
  { id: "floor", tool: "Bash", input: { command: "rm -rf /" } },
  { id: "save-unread", tool: "Bash", input: { command: "echo 'unterminated" }, respond: { behavior: "allow", rememberCommand: true } },
  { id: "unread", tool: "Bash", input: { command: "echo 'unterminated" }, respond: { behavior: "deny" } },
  // A saved tool grant, and the tools it does not reach.
  { id: "tool", tool: "mcp__data__list_tables", input: {} },
  { id: "tool-other", tool: "mcp__data__describe_table", input: { name: "a" }, respond: { behavior: "deny" } },
  { id: "outbound", tool: "mcp__data__send_message", input: { text: "hello" }, respond: { behavior: "deny" } },
  // The bot's own files.
  { id: "own-cat", tool: "Bash", input: { command: "cat note.md" } },
  { id: "own-read", tool: "Read", input: (dir, bot) => ({ file_path: join(dir, "workspaces", bot, "note.md") }) },
  { id: "other-read", tool: "Read", input: (dir) => ({ file_path: join(dir, "config.json") }), respond: { behavior: "deny" } },
  // Names that look like the bot's own file and are not.
  { id: "dot-name", tool: "Read", input: (dir, bot) => ({ file_path: join(dir, "workspaces", bot, "..notes.md") }), respond: { behavior: "deny" } },
  { id: "next-line", tool: "Bash", input: { command: "cat note.md\u0085" }, respond: { behavior: "deny" } },
  // "Allow for this request" lasts for the turn and for that tool; a refusal or a tool that can change things keeps none.
  { id: "turn-refused", tool: "Read", input: (dir) => ({ file_path: join(dir, "config.json") }), respond: { behavior: "deny", allowTurn: true } },
  { id: "turn-allow", tool: "Read", input: (dir) => ({ file_path: join(dir, "config.json") }), respond: { behavior: "allow", allowTurn: true } },
  { id: "turn-allowed", tool: "Read", input: (dir) => ({ file_path: join(dir, "bots.json") }) },
  { id: "turn-other-tool", tool: "Glob", input: { pattern: "*.json" }, respond: { behavior: "deny" } },
  { id: "turn-shell", tool: "Bash", input: { command: "echo turn" }, respond: { behavior: "allow", allowTurn: true } },
  { id: "turn-shell-again", tool: "Bash", input: { command: "echo turn" }, respond: { behavior: "deny" } },
  { id: "own-write", tool: "Bash", input: { command: "cat note.md > copy.md" }, respond: { behavior: "deny" } },
];
const dataGrant = `provider-tool:claude:data:list_tables:${createHash("sha256").update('{"builtin":"data"}').digest("hex").slice(0, 16)}`;

async function claudeAutoVerdictTrace(t, side) {
  const rig = await claudeAskRig(t, side, {
    config: { safetyFloor: { enabled: true } },
    prepare: async ({ children, dir, owner, bot, thread }) => {
      for (const folder of [join(dir, "workspaces", bot), join(dir, "task-workspaces", bot, thread)]) {
        await mkdir(folder, { recursive: true });
        await writeFile(join(folder, "note.md"), "fixture note\n");
        await writeFile(join(folder, "..notes.md"), "fixture note\n");
        await symlink(join(dir, "config.json"), join(folder, "note.md\u0085"));
      }
      const seeding = await startNode(children, dir, owner);
      const saved = await call({ ...seeding, owner }, "PATCH", `/api/bots/${bot}`, { alwaysAllow: [dataGrant] });
      assert.equal(saved.status, 200, JSON.stringify(saved.body));
      await waitForExit(seeding.child, { signal: "SIGTERM" });
    },
  });
  const { dir, bot, thread, api, stream, finish, turnLaunch, askSocket, taskActivity, shape, runtimeShape } = rig;
  const roots = [await realpath(dir), dir];
  const local = (value) => JSON.parse([...roots.map((root) => [root, "<workspace>"]), [bot, "<bot>"], [thread, "<thread>"]]
    .reduce((text, [from, to]) => text.replaceAll(from, to), JSON.stringify(value))
    // A chip cuts its summary, which can leave part of an ID.
    .replace(/<workspace>\/workspaces\/[0-9a-f-]+/g, "<workspace>/workspaces/<bot>"));

  const sent = await call(api, "POST", `/api/bots/${bot}/messages`, { threadId: thread, text: "Use the fixture tools.", sendId: randomUUID() });
  assert.equal(sent.status, 202, JSON.stringify(sent.body));
  const { event: started } = await stream.until((frame) => frame.kind === "runtime" && frame.event.type === "turn.started" && frame.event.threadId === thread);
  const engine = await askSocket((await turnLaunch(new Set())).pid);
  const used = new Set();
  const next = async (matches) => {
    const frame = await stream.until((candidate) => !used.has(candidate) && matches(candidate));
    used.add(frame);
    return frame;
  };
  const asks = {};
  for (const ask of AUTO_ASKS) {
    t.diagnostic(`${side} ${ask.id}`);
    engine.ask(ask.id, ask.tool, typeof ask.input === "function" ? ask.input(dir, bot) : ask.input);
    const resolved = () => next((frame) => frame.kind === "runtime" && frame.event.type === "request.resolved" && frame.event.requestId === ask.id);
    const { event: opened } = await next((frame) => frame.kind === "runtime" && frame.event.type === "request.opened" && frame.event.requestId === ask.id);
    const entry = asks[ask.id] = { opened: runtimeShape(opened) };
    if (ask.respond) {
      const { message: card } = await next((frame) => frame.kind === "message" && frame.message.card?.requestId === ask.id);
      entry.card = shape(card);
      entry.waiting = await taskActivity();
      const respond = (answer) => call(api, "POST", `/api/bots/${bot}/respond`, { threadId: thread, requestId: ask.id, ...answer });
      entry.responded = await respond(ask.respond);
      if (ask.again) entry.again = await respond(ask.again);
      entry.answer = await engine.answer(ask.id);
      entry.resolved = runtimeShape((await resolved()).event);
    } else {
      entry.answer = await engine.answer(ask.id);
      entry.resolved = runtimeShape((await resolved()).event);
      const { message: chip } = await next((frame) => frame.kind === "message" && frame.threadId === thread
        && /^(approved |notice: )/.test(frame.message.tool?.name ?? ""));
      entry.chip = shape(chip);
      entry.after = await taskActivity();
    }
  }
  await writeFile(finish, "finish");
  const { event: completed } = await next((frame) => frame.kind === "runtime" && frame.event.type === "turn.completed" && frame.event.turnId === started.turnId);
  const history = await call(api, "GET", `/api/threads/${thread}/messages`);
  const cardIds = history.body.messages.flatMap((message) => message.card?.requestId ?? []);
  const journal = join(dir, "decisions");
  let decisions;
  await waitFor(async () => {
    const files = (await readdir(journal)).sort();
    const rows = (await Promise.all(files.map((file) => readFile(join(journal, file), "utf8")))).join("").trim().split("\n");
    decisions = rows.map(JSON.parse).map(({ at: _at, threadId: _thread, botId: _bot, ...row }) => row);
    return decisions.some((row) => row.requestId === "own-write" && row.decision === "user-denied");
  }, 5_000);
  const rules = JSON.parse(await readFile(join(dir, "command-allowlist.json"), "utf8"));
  return local({
    asks, completed: completed.ok, cardIds, decisions,
    rules: rules.rules.map(({ command, cwd, providerInstanceId }) => ({ command, cwd, providerInstanceId })),
  });
}

test("Claude Ask-mode auto verdicts match pinned Node", {
  skip: process.platform === "win32", timeout: 90_000,
}, async (t) => {
  const node = await claudeAutoVerdictTrace(t, "node");
  const rust = await claudeAutoVerdictTrace(t, "rust");
  const carded = AUTO_ASKS.filter((ask) => ask.respond).map((ask) => ask.id);
  assert.deepEqual(node.cardIds, carded);
  assert.deepEqual(node.rules.map((rule) => rule.command), ["echo saved fixture", "rm -rf /", "echo 'unterminated"]);
  assert.deepEqual(node.decisions.filter((row) => row.decision.startsWith("auto-")).map((row) => [row.requestId, row.decision, row.source]), [
    ["saved", "auto-approved", "command-allowlist"],
    ["floor", "auto-denied", "safety-floor"],
    ["tool", "auto-approved", "tool-allowlist"],
    ["own-cat", "auto-approved", "own-files"],
    ["own-read", "auto-approved", "own-files"],
    ["turn-allowed", "auto-approved", "turn-allow"],
  ]);
  assert.equal(node.asks.floor.answer.behavior, "deny");
  assert.equal(node.asks.unsaved.responded.status, 403);
  assert.equal(node.asks.sandbox.responded.status, 403);
  assert.equal(node.asks["sandbox-always"].answer.behavior, "allow");
  assert.equal(node.asks["sandbox-always"].answer.updatedPermissions, undefined);
  assert.equal(node.asks.outbound.card.card.heldCode, "approval.held.outbound");
  for (const id of Object.keys(node.asks)) assert.deepEqual(rust.asks[id], node.asks[id], id);
  assert.deepEqual(rust, node);
});

const QUESTIONS = [
  { question: "Which day?", header: "Schedule", options: [{ label: "Monday", description: "Start of the week" }, { label: "Friday" }, { label: "Monday" }, "Sunday"] },
  { question: "  Which extras?  ", multiSelect: true, options: ["Tea", { label: "x".repeat(130) }] },
  { question: "" },
];
const QUESTION_ASKS = [
  { id: "native", tool: "AskUserQuestion", input: { questions: QUESTIONS },
    message: "The user answered your questions.\n\nQ: Which day?\nA: Friday\n\nQ: Which extras?\nA: Tea, cake" },
  { id: "native-lines", tool: "AskUserQuestion", input: { questions: [{ question: "Why?", options: [] }] },
    message: 'The user answered your questions.\n\nAnswers (JSON):\n[["Why?","one\\ntwo"]]' },
  { id: "native-free", tool: "AskUserQuestion", input: { questions: [{ question: "Name it", options: ["a", "b"] }] }, message: "  anything at all  " },
  { id: "choices", tool: "ask_user", input: { question: "Which colour?", choices: ["Red", { label: "Blue", description: "sky" }, "Red"] }, message: "Blue" },
  { id: "several", tool: "ask_user", input: { questions: [{ question: "Size?", options: ["S", "L"] }, { question: "Cut?" }] },
    message: "The user answered your questions.\n\nQ: Size?\nA: L" },
  { id: "pick-many", tool: "ask_user", input: { question: "Which days?", multiSelect: true, choices: ["Mon", "Tue"] },
    message: "The user answered your questions.\n\nQ: Which days?\nA: Mon, Tue" },
  { id: "silent", tool: "ask_user", input: { question: "Anything else?" }, message: "" },
];

async function claudeQuestionTrace(t, side) {
  const { dir, finish, bot, thread, api, stream, turnLaunch, askSocket, taskActivity, shape, runtimeShape } = await claudeAskRig(t, side);
  const used = new Set();
  const next = async (matches) => {
    const frame = await stream.until((candidate) => !used.has(candidate) && matches(candidate));
    used.add(frame);
    return frame;
  };
  const runtime = (type, id) => next((frame) => frame.kind === "runtime" && frame.event.type === type && (!id || frame.event.requestId === id));
  const respond = (requestId, answer) => call(api, "POST", `/api/bots/${bot}/respond`, { threadId: thread, requestId, ...answer });
  const sent = await call(api, "POST", `/api/bots/${bot}/messages`, { threadId: thread, text: "Ask me.", sendId: randomUUID() });
  assert.equal(sent.status, 202, JSON.stringify(sent.body));
  const { event: started } = await runtime("turn.started");
  const engine = await askSocket((await turnLaunch(new Set())).pid);
  // ask_user has no tool call ID of its own.
  const unnamed = (value, requestId) => JSON.parse(JSON.stringify(value).replaceAll(requestId, "<request>"));
  const open = async (ask) => {
    engine.ask(ask.id, ask.tool, ask.input);
    const { event: opened } = await runtime("request.opened");
    const { message: card } = await next((frame) => frame.kind === "message" && frame.message.card?.requestId === opened.requestId);
    return { opened, card };
  };
  const trace = { asks: {} };
  for (const ask of QUESTION_ASKS) {
    t.diagnostic(`${side} ${ask.id}`);
    const { opened, card } = await open(ask);
    const waiting = await taskActivity();
    const responded = await respond(opened.requestId, { behavior: "answer", message: ask.message });
    const answer = await engine.answer(ask.id);
    const { event: resolved } = await runtime("request.resolved", opened.requestId);
    const history = await call(api, "GET", `/api/threads/${thread}/messages`);
    const settled = history.body.messages.find((message) => message.id === card.id);
    trace.asks[ask.id] = unnamed({
      opened: runtimeShape(opened), card: shape(card), waiting, responded, answer, resolved: runtimeShape(resolved),
      settled: shape(settled), after: await taskActivity(),
    }, opened.requestId);
  }
  for (const [id, tool, input] of [["unasked", "AskUserQuestion", { questions: [{ options: [] }] }], ["empty", "ask_user", {}]]) {
    engine.ask(id, tool, input);
    trace[id] = await engine.answer(id);
  }

  // The words a schema refusal uses are the MCP SDK's own; only the refusal is compared.
  const invalid = [{ question: "Pick", choices: [4] }, { questions: Array.from({ length: 5 }, () => ({ question: "Q?" })) }, { questions: [{}] }];
  for (const [index, input] of invalid.entries()) {
    engine.ask(`invalid-${index}`, "ask_user", input);
    trace[`invalid-${index}`] = (await engine.answer(`invalid-${index}`)).ok;
  }

  const { opened, card } = await open({ id: "left", tool: "ask_user", input: { question: "Still there?", choices: ["Yes", "No"] } });
  const dismiss = await respond(opened.requestId, { behavior: "answer", message: "x", dismiss: true });
  const denied = await respond(opened.requestId, { behavior: "deny" });
  const stopped = await call(api, "POST", `/api/bots/${bot}/interrupt`, { threadId: thread, turnId: started.turnId });
  const { event: resolved } = await runtime("request.resolved", opened.requestId);
  const { event: completed } = await runtime("turn.completed");
  const history = await call(api, "GET", `/api/threads/${thread}/messages`);
  trace.stop = unnamed({
    dismiss, denied, stopped, resolved: runtimeShape(resolved), ok: completed.ok,
    card: shape(history.body.messages.find((message) => message.id === card.id)),
    // Pinned Node settles the task a moment after it publishes the end of the turn, and leaves it waiting on the card.
    after: await (async () => { await new Promise((resolve) => setTimeout(resolve, 2_000)); return taskActivity(); })(),
  }, opened.requestId);
  const journal = join(dir, "decisions");
  trace.decisions = await waitFor(async () => {
    const files = (await readdir(journal)).sort();
    const rows = (await Promise.all(files.map((file) => readFile(join(journal, file), "utf8")))).join("").trim().split("\n")
      .map(JSON.parse).map(({ at: _at, threadId: _thread, botId: _bot, requestId, ...row }) => ({ ...row, requestId: /^[0-9a-f-]{36}$/.test(requestId) ? "<request>" : requestId }));
    return rows.length > QUESTION_ASKS.length && rows;
  }, 5_000);
  await writeFile(finish, "finish");
  const unanswered = await respond(opened.requestId, { behavior: "answer", dismiss: true });
  const blank = await respond(opened.requestId, { behavior: "answer", message: "  " });
  const late = await respond(opened.requestId, { behavior: "answer", message: " Yes " });
  const { event: lateDone } = await runtime("turn.completed");
  const repeated = await respond(opened.requestId, { behavior: "answer", message: "Yes" });
  const changed = await respond(opened.requestId, { behavior: "answer", message: "No" });
  const closed = await respond(opened.requestId, { behavior: "answer", dismiss: true });
  const page = (await call(api, "GET", `/api/threads/${thread}/messages`)).body.messages;
  const said = page.findLast((message) => message.role === "user");
  trace.late = unnamed({
    unanswered, blank, late, repeated, changed, closed, ok: lateDone.ok,
    card: shape(page.find((message) => message.id === card.id)),
    said: { text: said.text, replies: said.replyToId === card.id, sendId: said.sendId.replace(/[0-9a-f]{32}$/, "<digest>") },
    after: await (async () => { await new Promise((resolve) => setTimeout(resolve, 2_000)); return taskActivity(); })(),
  }, opened.requestId);
  return trace;
}

test("Claude question cards match pinned Node", {
  skip: process.platform === "win32", timeout: 90_000,
}, async (t) => {
  const node = await claudeQuestionTrace(t, "node");
  const rust = await claudeQuestionTrace(t, "rust");
  assert.equal(node.asks.native.card.card.requestType, "question");
  assert.equal(node.asks.native.settled.card.answered, "answer");
  assert.deepEqual(node.asks.native.answer.updatedInput.answers, { "Which day?": "Friday", "Which extras?": "Tea, cake" });
  assert.equal(node.asks.silent.answer.content[0].text, "No answer was given — use your best judgment.");
  assert.equal(node.stop.card.card.answered, undefined, "a question outlives Stop");
  assert.equal(node.stop.dismiss.status, 409);
  assert.deepEqual(node.asks.native.settled.card.answeredBy, { kind: "loopback" });
  for (const id of Object.keys(node.asks)) assert.deepEqual(rust.asks[id], node.asks[id], id);
  assert.deepEqual(node.late.late.body, { ok: true, outcome: "answered", late: true });
  assert.deepEqual(rust.late, node.late);
  assert.deepEqual(rust, node);
});

// Where the dispatch is deliberately stricter than the pinned source. Each case pins what Node does, then what differs.
const GOOGLE_TOKEN = `ya29.${"a".repeat(32)}`;

async function claudeHardeningTrace(t, side) {
  const rig = await claudeAskRig(t, side, {
    env: {
      FAKE_CLAUDE_PERMISSION_LOG: (root) => join(root, "permissions.jsonl"),
      FAKE_CLAUDE_PERMISSION_ASKS: () => JSON.stringify([{ tool_name: "Bash", input: { command: "echo bare" } }, {
        tool_name: "Bash", input: { command: "echo suggestion" },
        permission_suggestions: [{ type: "addRules", rules: [{ toolName: "Bash", ruleContent: "echo:*" }], behavior: "allow", destination: "localSettings" }],
      }]),
    },
    prepare: async ({ dir, bot, thread }) => {
      await mkdir(join(dir, "outside", "deep"), { recursive: true });
      await writeFile(join(dir, "outside", "note.md"), "not the bot's\n");
      for (const folder of [join(dir, "workspaces", bot), join(dir, "task-workspaces", bot, thread)]) {
        await mkdir(folder, { recursive: true });
        await writeFile(join(folder, "note.md"), "fixture note\n");
        await symlink(join(dir, "outside", "deep"), join(folder, "away"));
        await symlink(join(dir, "outside", "note.md"), join(folder, "note.md\u00a0"));
      }
    },
  });
  const { root, dir, bot, thread, api, stream, finish, turnLaunch, askSocket, cardFrame, shape } = rig;
  const respond = (requestId, answer) => call(api, "POST", `/api/bots/${bot}/respond`, { threadId: thread, requestId, ...answer });
  const sent = await call(api, "POST", `/api/bots/${bot}/messages`, { threadId: thread, text: "Use the fixture tools.", sendId: randomUUID() });
  assert.equal(sent.status, 202, JSON.stringify(sent.body));
  const trace = {};

  const carded = (command) => stream.until((frame) => frame.kind === "message" && frame.threadId === thread && frame.message.card?.subtitle === command);
  for (const command of ["echo bare", "echo suggestion"]) {
    const { message } = await carded(command);
    await respond(message.card.requestId, { behavior: "allow", always: true });
  }
  const answers = await waitFor(async () => {
    const rows = (await readFile(join(root, "permissions.jsonl"), "utf8").catch(() => "")).split("\n").filter(Boolean).map(JSON.parse);
    return rows.some((row) => row.answer.updatedPermissions) && rows.filter((row) => "toolUseID" in row.answer);
  }, 5_000);
  assert.equal(answers.length, 2, JSON.stringify(answers));
  trace.bare = answers[0].answer.updatedPermissions ?? null;
  trace.permissions = answers[1].answer.updatedPermissions;

  const engine = await askSocket((await turnLaunch(new Set())).pid);
  engine.ask("token", "Bash", { command: `echo ${GOOGLE_TOKEN}` });
  const { message: tokenCard } = await cardFrame("token");
  trace.token = { card: shape(tokenCard).card, remembered: (await respond("token", { behavior: "allow", rememberCommand: true })).status };
  if (trace.token.remembered !== 200) await respond("token", { behavior: "allow" });
  await engine.answer("token");
  trace.token.saved = await readFile(join(dir, "command-allowlist.json"), "utf8").catch(() => "");

  engine.ask("climb", "Bash", { command: "cat away/../note.md" });
  const climbed = await stream.until((frame) => frame.kind === "message" && frame.threadId === thread
    && (frame.message.card?.requestId === "climb" || /^approved .*away/.test(frame.message.tool?.name ?? "")));
  trace.climb = climbed.message.card ? "card" : climbed.message.tool.name;
  if (climbed.message.card) await respond("climb", { behavior: "deny" });
  await engine.answer("climb");

  engine.ask("space", "Bash", { command: "cat note.md\u00a0" });
  const spaced = await stream.until((frame) => frame.kind === "message" && frame.threadId === thread
    && (frame.message.card?.requestId === "space" || /^approved .*cat note\.md/.test(frame.message.tool?.name ?? "")));
  trace.space = spaced.message.card ? "card" : "approved";
  if (spaced.message.card) await respond("space", { behavior: "deny" });
  await engine.answer("space");
  await writeFile(finish, "finish");
  await stream.until((frame) => frame.kind === "runtime" && frame.event.type === "turn.completed");
  return trace;
}

test("Claude Ask-mode stays stricter than pinned Node where Node is wrong", {
  skip: process.platform === "win32", timeout: 90_000,
}, async (t) => {
  const node = await claudeHardeningTrace(t, "node");
  const rust = await claudeHardeningTrace(t, "rust");

  // A shell the CLI suggests nothing for gets no rule: "for this session" never widens to every command.
  assert.equal(node.bare, null);
  assert.equal(rust.bare, null);

  // OpenMausBot#9564: "for this session" must not write a settings file.
  assert.deepEqual(node.permissions.map((rule) => rule.destination), ["session"]);
  assert.deepEqual(rust.permissions, node.permissions);

  // OpenMausBot#9706: a Google access token is a credential, so it is masked and never saved.
  assert.ok(!JSON.stringify(rust.token).includes(GOOGLE_TOKEN), JSON.stringify(rust.token));
  assert.equal(rust.token.card.subtitle, `echo «redacted ${GOOGLE_TOKEN.length} chars»`);
  assert.equal(rust.token.card.commandAllowlist, undefined);
  assert.equal(rust.token.remembered, 403);
  assert.deepEqual(rust.token, node.token);

  // `..` after a link: the shell reads outside the bot's folder, Node resolves it by spelling.
  assert.equal(node.climb, "approved Bash (its own files): cat away/../note.md");
  assert.equal(rust.climb, "card");

  // Node trims a no-break space off the command; the shell opens the name that ends in it.
  assert.equal(node.space, "approved");
  assert.equal(rust.space, "card");
});

const run = promisify(execFile);

async function seedWorkspace(root, mode) {
  const { stdout } = await run(process.execPath, [
    upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, mode, randomUUID(),
  ], { env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 20_000 });
  await writeFile(join(root, "environment-id"), randomUUID());
  return JSON.parse(stdout.trim().split("\n").at(-1));
}

async function seed(root, mode = "seed-conversation-writes") {
  const seeded = await seedWorkspace(root, mode);
  const { held, unread } = seeded.conversation;
  const now = Date.now();
  const line = (fields) => ({ at: now - 60_000, kind: "message", from: "Fixture Starter", botId: seeded.bot, ...fields });
  // Keys deliberately out of Node's schema order, with an unknown key and duplicate seen asks.
  await writeFile(join(root, INBOX_FILE), JSON.stringify({
    seenAsks: ["ask-a", "ask-b", "ask-a"],
    lines: [
      line({ text: "News in the unread conversation", id: "line-unread", threadId: unread, extra: 1 }),
      line({ threadId: unread, id: "line-unread-result", kind: "result", text: "Finished work", job: unread }),
      line({ id: "line-held", threadId: held, text: "News in the held conversation", groupId: undefined }),
      line({ id: "line-main", threadId: seeded.active, text: "Main news", untilReply: false }),
      line({ id: "line-guest", threadId: unread, text: "Guest news", guest: "guest-key" }),
      line({ id: "line-old", threadId: seeded.firstTask, text: "Old news", at: now - 40 * DAY }),
      line({ id: "line-fraction", threadId: unread, text: "Fractional time", at: now - 120_000.5, seen: false, done: false }),
    ],
    version: 1,
  }), { mode: 0o600 });
  return seeded;
}

async function copyWorkspace(source, target) {
  await cp(source, target, {
    recursive: true,
    filter: (path) => ![LEASE_FILE, "tmp"].some((name) => path === join(source, name)) && !path.endsWith(".sock"),
  });
}

async function fixture(t, prefix) {
  const root = await mkdtemp(join(tmpdir(), prefix));
  const children = [];
  const streams = [];
  t.after(async () => {
    streams.forEach((stream) => stream.close());
    await Promise.all(children.map((child) => waitForExit(child, { signal: "SIGTERM" })));
    await removeTempDir(root);
  });
  return { root, children, streams };
}

async function startRust(children, dir, owner, env = {}, executable = binary, companionToken) {
  const child = spawn(executable, [], { stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: dir, OMB_DESKTOP_PARENT: "1", ...env } });
  children.push(child);
  const stdout = createInterface({ input: child.stdout });
  child.once("close", () => stdout.close());
  const [line] = await Promise.race([
    once(stdout, "line", { signal: AbortSignal.timeout(10_000) }),
    once(child, "exit").then(([code, signal]) => assert.fail(`Rust exited before listening: ${code ?? signal}`)),
  ]);
  const url = line.split(" ").at(-1);
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner, companionToken }) + "\n");
  await waitFor(async () => (await call({ url }, "GET", "/api/auth/session", undefined, {
    origin: url, "sec-fetch-site": "same-origin", [ownerHeader]: owner,
  })).status === 200, 3_000);
  return { child, url };
}

async function startNode(children, dir, owner, companionToken) {
  const port = await freePortBlock([0, 1]);
  const env = verificationServerEnvironment({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", OMB_VERIFY_LOOPBACK_ONLY: "1",
    ...(companionToken ? { OMB_TEST_DESKTOP_COMPANION_TOKEN: companionToken } : {}),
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

async function call(server, method, path, body, headers) {
  const response = await fetch(server.url + path, {
    method, signal: AbortSignal.timeout(5_000),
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

function withoutCursor({ status, body }) {
  const { cursor: _cursor, ...rest } = body;
  return { status, body: rest };
}

async function views(server, seeded) {
  return {
    snapshot: withoutCursor(await call(server, "GET", SNAPSHOT)),
    notifications: await call(server, "GET", "/api/notifications"),
    inbox: await call(server, "GET", "/api/inbox"),
    count: await call(server, "GET", "/api/inbox/count"),
    search: await call(server, "GET", `/api/search?q=persisted`),
    unreadPage: await call(server, "GET", `/api/threads/${seeded.conversation.unread}/messages`),
  };
}

const frameShape = ({ seq: _seq, cursor: _cursor, ...frame }) => frame;

function writeScript(seeded, owner) {
  const { bot, firstTask, conversation: { held, unread } } = seeded;
  const read = `/api/bots/${bot}/read`;
  const task = (thread) => `/api/bots/${bot}/tasks/${thread}`;
  const refused = (path, method, body) => [
    [method, path, body, { [ownerHeader]: "x".repeat(43), "content-type": "application/json" }],
    [method, path, body, { "content-type": "application/json" }],
    [method, path, body, { [ownerHeader]: owner, origin: "https://elsewhere.example", "content-type": "application/json" }],
    [method, path, body, { [ownerHeader]: owner, "sec-fetch-site": "cross-site", "content-type": "application/json" }],
  ];
  return [
    ...refused(read, "POST", { threadId: unread }),
    ...refused(task(firstTask), "PATCH", { title: "Forged" }),
    ...refused("/api/notifications/read-all", "POST", {}),
    ...refused("/api/notifications/clear", "POST", {}),
    ...refused("/api/notifications/note-held/read", "POST", {}),
    ["POST", read, { threadId: held, reason: "seen" }],
    ["POST", read, { threadId: unread, reason: "seen" }],
    ["POST", read, { threadId: held }],
    ["POST", read, {}],
    ["POST", read, { threadId: "not a task" }],
    ["POST", read, { threadId: "missing-thread" }],
    ["POST", "/api/bots/missing-bot/read", {}],
    ["POST", read, "{not json"],
    ["PATCH", task(firstTask), { title: "\uFEFF  Renamed persisted conversation  " }],
    ["PATCH", task(firstTask), { pinned: true }],
    ["PATCH", task(firstTask), { archivedAt: 1_700_000_000_123 }],
    ["PATCH", task(firstTask), { archivedAt: null, pinned: false }],
    ["PATCH", task(unread), { snoozedUntil: 0 }],
    ["PATCH", task(firstTask), { title: 5 }],
    ["PATCH", task(firstTask), { unread: true }],
    ["PATCH", task(firstTask), { archivedAt: -1 }],
    ["PATCH", task(firstTask), []],
    ["PATCH", task("missing-thread"), { title: "Nobody" }],
    ["POST", "/api/notifications/note-held/read", {}],
    ["POST", "/api/notifications/note-held/read", {}],
    ["POST", "/api/notifications/missing-note/read", {}],
    ["POST", "/api/notifications/read-all", {}],
    ["POST", "/api/notifications/clear?before=1700000000004", {}],
    ["POST", "/api/notifications/clear?before=soon", {}],
    ["POST", "/api/notifications/clear", {}],
  ];
}

async function replay(server, script) {
  const answers = [];
  for (const [method, path, body, headers] of script) {
    answers.push({ request: `${method} ${path}`, ...await call(server, method, path, body, headers) });
  }
  return answers;
}

test("desktop selection persists a different conversation in the default Rust backend", {
  skip: process.platform === "win32", timeout: 85_000,
}, async (t) => {
  const { root, children, streams } = await fixture(t, "omb-production-selection-");
  const nodeDir = await mkdtemp(join(root, "node-"));
  const rustDir = join(root, "rust");
  const seeded = await seed(nodeDir);
  await copyWorkspace(nodeDir, rustDir);
  const owner = randomBytes(32).toString("base64url");
  const node = { ...await startNode(children, nodeDir, owner), owner };
  const rust = { ...await startRust(children, rustDir, owner), owner };
  const { bot, active, firstTask, conversation: { unread, held } } = seeded;
  const task = (thread) => `/api/bots/${bot}/tasks/${thread}`;
  const before = await Promise.all([node, rust].map((server) => views(server, seeded)));
  assert.deepEqual(before[1], before[0]);
  const reads = [];
  for (const [server, directory] of [[node, nodeDir], [rust, rustDir]]) {
    const stream = await openSse(server.url + "/api/events?frames=thread", { [ownerHeader]: owner });
    streams.push(stream);
    await stream.until((frame) => frame.kind === "hello");
    const atStart = await call(server, "POST", task(unread) + "?seen=0&seen=1&messages=0&messages=-1", {});
    assert.equal(atStart.status, 200);
    assert.equal(atStart.body.bot.threadId, unread);
    assert.equal(atStart.body.bot.mainThreadId, active);
    assert.equal(atStart.body.bot.messages, undefined);
    assert.deepEqual(await call(server, "GET", "/api/notifications"), before[0].notifications);
    assert.deepEqual(await call(server, "GET", "/api/inbox"), before[0].inbox);
    await stream.until((frame) => frame.kind === "bot" && frame.bot?.threadId === unread);
    const denied = await call(server, "POST", task(held), {}, { [ownerHeader]: owner, origin: "https://elsewhere.example" });
    assert.equal(denied.status, 403);
    assert.equal((await call(server, "GET", SNAPSHOT)).body.bots.find((row) => row.id === bot).threadId, unread);

    const selected = await call(server, "POST", task(unread) + "?seen=0&messages=1", {});
    assert.equal(selected.status, 200);
    assert.equal(selected.body.bot.messages.length, 1);
    const cursorTask = await call(server, "POST", task(firstTask) + "?seen=0&messages=0", {});
    assert.equal(cursorTask.status, 200);
    assert.ok(!JSON.stringify(cursorTask).includes("fixture-private-provider-cursor"));
    let savedBot;
    await waitFor(async () => {
      savedBot = JSON.parse(await readFile(join(directory, "bots.json"), "utf8")).find(({ id }) => id === bot);
      return savedBot.threadId === firstTask;
    }, 3_000);
    const registry = new DatabaseSync(join(directory, "registry.db"), { readOnly: true });
    try {
      const { record } = registry.prepare("SELECT record FROM threads WHERE owner_kind = 'bot' AND owner_id = ? AND thread_id = ?").get(bot, firstTask);
      assert.deepEqual(JSON.parse(record).resumeCursors, { claude: "fixture-private-provider-cursor" });
    } finally {
      registry.close();
    }
    if (server === rust) {
      assert.deepEqual(savedBot.resumeCursors, { claude: "fixture-private-provider-cursor" });
      assert.equal(savedBot.mainThreadKept.id, active);
    }
    const full = await call(server, "POST", task(held), {});
    assert.equal(full.status, 200);
    assert.equal(full.body.bot.messages.length, 2);
    assert.equal(full.body.bot.tasks.find((task) => task.threadId === held).heldUnread, seeded.conversation.heldReply);
    assert.notDeepEqual(await call(server, "GET", "/api/inbox"), before[0].inbox);
    assert.notDeepEqual(await call(server, "GET", "/api/notifications"), before[0].notifications);
    const edited = await call(server, "PATCH", task(unread), { title: "Later conversation" });
    assert.equal(edited.status, 200);
    assert.equal(edited.body.bot.threadId, held, "metadata write must keep the newly selected thread");
    const absent = await call(server, "POST", task("no-such-thread"), {});
    assert.equal(absent.status, 404);
    const bad = await call(server, "POST", task(active) + "?messages=-1", {});
    assert.equal(bad.status, 400);
    reads.push({ atStart, selected, full, edited, views: await views(server, seeded) });
  }
  assert.deepEqual(reads[1], reads[0]);
  const leaseFile = join(rustDir, LEASE_FILE);
  const leaseRecord = await readFile(leaseFile);
  const generationPath = join(rustDir, "registry.generation");
  const generation = await readFile(generationPath);
  await writeFile(leaseFile, "{}");
  try {
    const lost = await call(rust, "POST", task(active) + "?seen=0&messages=0", {});
    assert.equal(lost.status, 500);
    assert.deepEqual(await readFile(generationPath), generation);
  } finally {
    await writeFile(leaseFile, leaseRecord);
  }
  assert.deepEqual(await views(rust, seeded), reads[0].views);
  streams.forEach((stream) => stream.close());
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const reopened = { ...await startNode(children, rustDir, owner), owner };
  assert.deepEqual(await views(reopened, seeded), reads[0].views);
});

test("Claude dispatch stays off unless OMB_CLAUDE_DISPATCH is 1", {
  skip: process.platform === "win32", timeout: 45_000,
}, async (t) => {
  const { root, children } = await fixture(t, "omb-claude-switch-off-");
  const dir = join(root, "workspace");
  await mkdir(dir);
  const { bot, active: thread } = await seedWorkspace(dir, "seed-http");
  const cli = join(root, "claude");
  const launched = join(root, "launched");
  await writeFile(cli, `#!/bin/sh\n: > '${launched}'\nexit 1\n`, { mode: 0o700 });
  await writeFile(join(dir, "config.json"), JSON.stringify({
    instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } },
  }));
  const owner = randomBytes(32).toString("base64url");
  for (const setting of [{}, { OMB_CLAUDE_DISPATCH: "0" }]) {
    const server = { ...await startRust(children, dir, owner, { HOME: root, PATH: process.env.PATH, ...setting }, dispatchBinary), owner };
    const sent = await call(server, "POST", `/api/bots/${bot}/messages`, { threadId: thread, text: "Stay off.", sendId: randomUUID() });
    assert.deepEqual(sent, { status: 503, body: { error: "message dispatch is unavailable" } });
    const stopped = await fetch(`${server.url}/api/bots/${bot}/interrupt`, {
      method: "POST", headers: { [ownerHeader]: owner, origin: server.url },
    });
    assert.equal(stopped.status, 404);
    await waitForExit(server.child, { signal: "SIGTERM" });
  }
  await assert.rejects(stat(launched), { code: "ENOENT" });
});

test("desktop conversation writes match pinned Node and survive switchback", {
  skip: process.platform === "win32", timeout: 180_000,
}, async (t) => {
  const { root, children, streams } = await fixture(t, "omb-conversation-writes-");
  const source = await mkdtemp(join(root, "seed-"));
  const seeded = await seed(source);
  const owner = randomBytes(32).toString("base64url");
  const nodeDir = join(root, "node"), rustDir = join(root, "rust");
  await copyWorkspace(source, nodeDir);
  await copyWorkspace(source, rustDir);

  const node = { ...await startNode(children, nodeDir, owner), owner };
  const rust = { ...await startRust(children, rustDir, owner), owner };
  const before = await Promise.all([node, rust].map((server) => views(server, seeded)));
  assert.deepEqual(before[1], before[0]);
  assert.equal(before[0].inbox.body.rows.filter((row) => row.unread).length >= 3, true);
  const desktop = { [ownerHeader]: owner, "sec-fetch-site": "same-origin" };
  await Promise.all(["", "?frames=thread"].flatMap((query) => [node, rust].map(async (server, index) => {
    const position = (query ? 2 : 0) + index;
    streams[position] = await openSse(`${server.url}/api/events${query}`, desktop);
  })));
  await Promise.all(streams.map((stream) => stream.until((frame) => frame.kind === "hello")));

  const script = writeScript(seeded, owner);
  const expected = await replay(node, script);
  const actual = await replay(rust, script);
  for (const [index, answer] of expected.entries()) assert.deepEqual(actual[index], answer, answer.request);
  assert.ok(expected.filter(({ status }) => status === 200).length >= 12);

  const marker = "PATCH-DONE";
  for (const server of [node, rust]) {
    assert.equal((await call(server, "PATCH", `/api/bots/${seeded.bot}/tasks/${seeded.firstTask}`, { title: marker })).status, 200);
  }
  const settled = (frame) => frame.kind === "bot" && frame.bot?.tasks?.some((task) => task.title === marker);
  await Promise.all(streams.map((stream) => stream.until(settled, 10_000)));
  const frames = streams.map((stream) => stream.frames.filter((frame) => !["hello", "ping"].includes(frame.kind)).map(frameShape));
  assert.ok(frames[0].some((frame) => frame.kind === "notifications.read"));
  assert.ok(frames[2].some((frame) => frame.tasksPartial));
  assert.deepEqual(frames[1], frames[0], "whole bot frames");
  assert.deepEqual(frames[3], frames[2], "thread frames");

  const after = await Promise.all([node, rust].map((server) => views(server, seeded)));
  assert.deepEqual(after[1], after[0]);
  assert.notDeepEqual(after[0].snapshot, before[0].snapshot);
  const [nodeInbox, rustInbox] = await Promise.all([nodeDir, rustDir].map((dir) => readFile(join(dir, INBOX_FILE), "utf8")));
  assert.equal(rustInbox, nodeInbox);
  assert.ok(!nodeInbox.includes("line-old") && nodeInbox.includes(".5,"));
  assert.equal((await stat(join(rustDir, INBOX_FILE))).mode & 0o777, 0o600);

  streams.forEach((stream) => stream.close());
  await waitForExit(rust.child, { signal: "SIGTERM" });
  assert.equal(rust.child.exitCode, 0);
  const reopened = { ...await startNode(children, rustDir, owner), owner };
  assert.deepEqual(await views(reopened, seeded), after[0]);
  const next = await call(reopened, "PATCH", `/api/bots/${seeded.bot}/tasks/${seeded.firstTask}`, { pinned: true });
  assert.equal(next.status, 200);
  assert.equal(next.body.task.title, marker);
});

test("a Rust write survives SIGKILL and both backends reopen the same workspace", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const { root, children } = await fixture(t, "omb-conversation-kill-");
  const seeded = await seed(root);
  const owner = randomBytes(32).toString("base64url");
  const { conversation: { unread } } = seeded;

  const rust = { ...await startRust(children, root, owner), owner };
  const marked = await call(rust, "POST", `/api/bots/${seeded.bot}/read`, { threadId: unread });
  assert.equal(marked.status, 200);
  assert.equal(marked.body.bot.tasks.find((task) => task.threadId === unread).unread, false);
  const renamed = await call(rust, "PATCH", `/api/bots/${seeded.bot}/tasks/${unread}`, { title: "Killed after rename" });
  assert.equal(renamed.status, 200);
  assert.equal((await call(rust, "POST", "/api/notifications/read-all", {})).status, 200);
  rust.child.kill("SIGKILL");
  await once(rust.child, "exit");

  const restarted = { ...await startRust(children, root, owner), owner };
  const rustViews = await views(restarted, seeded);
  const task = rustViews.snapshot.body.bots[0].tasks.find((one) => one.threadId === unread);
  assert.equal(task.unread, false);
  assert.equal(task.title, "Killed after rename");
  assert.ok(rustViews.notifications.body.notifications.every((entry) => entry.read));
  restarted.child.kill("SIGKILL");
  await once(restarted.child, "exit");

  const node = { ...await startNode(children, root, owner), owner };
  assert.deepEqual(await views(node, seeded), rustViews);
});

async function verifyClaudeDispatch(t, mode, scenario = "success") {
  const discoveryRace = ["read-ack", "config-change"].includes(scenario);
  const pairedStream = scenario === "paired-stream";
  const replyRedaction = scenario === "reply-redaction";
  const stopFault = ["stop-fault", "stop-restart", "stop-switchback", "stop-unconfirmed", "stop-moved-leaf", "stop-terminal"].includes(scenario);
  const { root, children, streams } = await fixture(t, "omb-plain-claude-");
  const rustDir = join(root, "rust-workspace");
  await mkdir(rustDir);
  const { bot, active: thread } = await seedWorkspace(rustDir, mode);

  const owner = randomBytes(32).toString("base64url");
  const text = "Read the short release note.";
  const reply = "The fixture read the release note.";
  const shapeKey = "sk-ant-api03-" + "s".repeat(28);
  const streamChunkSize = 7;
  const envelopeBody = "private coordinator fixture canary";
  const envelope = `<openmaus-goal>${envelopeBody}</openmaus-goal>`;
  const authValue = "fixtureAuth" + randomUUID().replaceAll("-", "");
  const sample = (key) => `Visible text ${key} after the credential`;
  const safeShape = sample(`«redacted ${shapeKey.length} chars»`);
  const shellQuote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
  const configFor = async (side) => {
    const cli = join(root, side + "-claude");
    const log = join(root, side + "-launches.jsonl");
    const gate = join(root, side + "-finish");
    const executable = [process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(shellQuote).join(" ");
    const scriptedReply = replyRedaction ? sample(side === "rust" ? `${shapeKey} ${authValue}${envelope}` : shapeKey) : reply;
    await writeFile(cli, [
      "#!/bin/sh",
      "export FAKE_CLAUDE_TOOL_CALLS='[]'",
      `export FAKE_CLAUDE_STREAM_CADENCE=${streamChunkSize}:60`,
      ...(replyRedaction && side === "rust" ? [
        'test "${ANTHROPIC_AUTH_TOKEN:-}" = ' + shellQuote(authValue) + " || exit 91",
      ] : []),
      "export FAKE_CLAUDE_REPLIES=" + shellQuote(JSON.stringify([scriptedReply, scriptedReply])),
      "export FAKE_CLAUDE_LAUNCHES=" + shellQuote(log),
      'for arg in "$@"; do case "$arg" in --session-id|--resume) pwd -P >> ' + shellQuote(log + ".cwd") + "; break;; esac; done",
      ...(discoveryRace ? [
        'if [ "$1" = "--help" ]; then',
        "  touch " + shellQuote(gate + "-ready"),
        "  while [ ! -f " + shellQuote(gate) + " ]; do sleep 0.02; done",
        "fi",
      ] : []),
      ...(scenario === "failure-no-reply" ? ["export FAKE_CLAUDE_MODE=error-result"] : []),
      ...(stopFault || ["stop", "shutdown", "failure-digest-fault", "paired-stream"].includes(scenario) ? [
        "export FAKE_CLAUDE_MODE=slow",
        "export FAKE_CLAUDE_SLOW_FINISH_GATE=" + shellQuote(gate),
      ] : []),
      'exec ' + executable + ' "$@"',
      "",
    ].join("\n"), { mode: 0o700 });
    const configuredCli = scenario === "discovery-failure" ? cli + "-missing" : cli;
    return { log, gate, instances: { claude: { driver: "claudeAgent", config: { cli: configuredCli, tools: [] } } } };
  };
  const [nodeConfig, rustConfig] = await Promise.all([configFor("node"), configFor("rust")]);
  await writeFile(join(rustDir, "config.json"), JSON.stringify({ instances: rustConfig.instances }));
  const nodeDir = join(root, "node-workspace");
  let upstream;
  if (!discoveryRace && !pairedStream && !stopFault && scenario !== "failure-digest-fault") {
    await copyWorkspace(rustDir, nodeDir);
    await writeFile(join(nodeDir, "config.json"), JSON.stringify({ instances: nodeConfig.instances }));
    await mkdir(join(nodeDir, "tmp"), { recursive: true });
    upstream = await startNode(children, nodeDir, owner);
  }

  const followup = "Summarize the release note in one sentence.";
  const path = `/api/bots/${bot}/messages`;
  const historyPath = `/api/threads/${thread}/messages`;
  const expected = [text, followup].flatMap((message) => [
    { role: "user", kind: "text", text: message },
    { role: "bot", kind: "text", text: reply },
  ]);
  const exchange = (history) => history.filter((row) => [text, followup, reply].includes(row.text))
    .map(({ role, kind, text: message }) => ({ role, kind, text: message }));

  async function sendAndRead(server, log, registryPath) {
    const stream = await openSse(server.url + "/api/events?frames=thread", {
      [ownerHeader]: owner, "sec-fetch-site": "same-origin",
    });
    streams.push(stream);
    await stream.until((frame) => frame.kind === "hello");
    const turnsSeen = new Set();
    for (const [index, message] of [text, followup].entries()) {
      const payload = { threadId: thread, text: message, sendId: randomUUID() };
      const accepted = await call(server, "POST", path, payload);
      assert.equal(accepted.status, 202, JSON.stringify(accepted.body));
      assert.equal(accepted.body.threadId, thread);
      assert.equal(accepted.body.message.sendId, payload.sendId);
      const { event: started } = await stream.until((frame) => frame.kind === "runtime"
        && frame.event.type === "turn.started" && frame.event.threadId === thread
        && !turnsSeen.has(frame.event.turnId));
      turnsSeen.add(started.turnId);
      let session;
      if (registryPath || index === 0) {
        ({ event: session } = await stream.until((frame) => frame.kind === "runtime"
          && frame.event.type === "session.started" && frame.event.turnId === started.turnId));
        assert.equal(session.threadId, thread);
        assert.equal(session.provider, "claudeAgent");
        assert.equal(session.providerInstanceId, "claude");
        assert.match(session.sessionId, /^[a-z0-9-]+$/i);
        assert.ok(session.model, JSON.stringify(session));
        if (registryPath) {
          const registry = new DatabaseSync(registryPath, { readOnly: true });
          try {
            const { record } = registry.prepare("SELECT record FROM threads WHERE owner_kind = 'bot' AND owner_id = ? AND thread_id = ?").get(bot, thread);
            assert.equal(JSON.parse(record).resumeCursors.claude, session.sessionId);
          } finally {
            registry.close();
          }
        }
      }
      const { event: completed } = await stream.until((frame) => frame.kind === "runtime"
        && frame.event.type === "turn.completed" && frame.event.turnId === started.turnId);
      assert.equal(completed.ok, true);
      const events = stream.frames.filter((frame) => frame.kind === "runtime" && frame.event.turnId === started.turnId)
        .map(({ event }) => event);
      assert.ok(events.every((event) => event.threadId === thread));
      const deltas = events.slice(events.indexOf(started) + 1, events.indexOf(completed))
        .filter((event) => event.type === "content.delta" && event.streamKind === "assistant_text");
      assert.ok(deltas.length > 1, JSON.stringify(events));
      if (session) {
        assert.ok(events.indexOf(started) < events.indexOf(session));
        assert.ok(events.indexOf(session) < events.indexOf(deltas[0]));
      }
      assert.equal(deltas.map(({ delta }) => delta).join(""), reply);
      const itemId = deltas[0].itemId;
      assert.equal(typeof itemId, "string", JSON.stringify(deltas[0]));
      assert.ok(itemId.length > 0);
      assert.ok(deltas.every((event) => event.itemId === itemId), JSON.stringify(deltas));
      const itemCompleted = stream.frames.find((frame) => frame.kind === "runtime"
        && frame.event.type === "item.completed" && frame.event.turnId === started.turnId
        && frame.event.itemType === "assistant_text");
      assert.equal(itemCompleted?.event.itemId, itemId);
      const replyFrame = stream.frames.find((frame) => frame.kind === "message"
        && frame.threadId === thread && frame.message.turnId === started.turnId && frame.message.text === reply);
      assert.equal(replyFrame?.message.itemId, itemId);
      assert.ok(stream.frames.indexOf(itemCompleted) < stream.frames.indexOf(replyFrame));
      let history;
      await waitFor(async () => {
        const page = await call(server, "GET", historyPath);
        assert.equal(page.status, 200, JSON.stringify(page.body));
        history = page.body.messages;
        return history.filter((row) => row.role === "bot" && row.text === reply).length === index + 1
          && history.some((row) => row.sendId === payload.sendId && !row.requestPending);
      }, 10_000).catch(async (error) => {
        const launches = await readFile(log, "utf8").catch(() => "unavailable");
        throw new Error(`Claude turn did not settle. History ${JSON.stringify(history)}. Launches ${launches}`, { cause: error });
      });
      assert.equal(history.find((row) => row.id === replyFrame.message.id)?.itemId, itemId);
      const retried = await call(server, "POST", path, payload);
      assert.equal(retried.status, 202, JSON.stringify(retried.body));
      assert.equal(retried.body.message.id, accepted.body.message.id);
      const conflicting = await call(server, "POST", path, { ...payload, text: "Conflicting retry." });
      assert.equal(conflicting.status, 409, JSON.stringify(conflicting.body));
    }
    stream.close();
    const launches = (await readFile(log, "utf8")).trim().split("\n").map(JSON.parse);
    const turns = launches.filter(({ argv }) => argv.includes("stream-json") && !argv.includes("--no-session-persistence"));
    const fresh = turns.filter(({ argv }) => argv.includes("--session-id"));
    assert.equal(fresh.length, 1, JSON.stringify(turns));
    const page = await call(server, "GET", historyPath);
    assert.equal(page.status, 200, JSON.stringify(page.body));
    assert.deepEqual(exchange(page.body.messages), expected);
    return turns.map(({ argv }) => argv);
  }

  if (mode === "seed") {
    await assert.rejects(stat(join(rustDir, "messages.db")), { code: "ENOENT" });
  }
  const companionDir = join(root, "companion");
  const device = pairedStream ? await run(process.execPath, [
    upstreamPath("backend/rust/tests/fixtures/companion-direct.mjs"), "seed-local",
  ], { env: { HOME: root, OMB_COMPANION_DIR: companionDir }, timeout: 10_000 }) : undefined;
  const rust = await startRust(children, rustDir, owner, {
    OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: process.env.PATH,
    ...(replyRedaction && { ANTHROPIC_AUTH_TOKEN: authValue }),
    ...(device && { OMB_CONTRACT_COMPANION_DIR: companionDir, OMB_COMPANION_DIR: companionDir }),
  }, dispatchBinary);
  if (mode === "seed") {
    const idleStop = await call({ ...rust, owner }, "POST", `/api/bots/${bot}/interrupt`, {
      threadId: thread, turnId: randomUUID(),
    });
    assert.deepEqual(idleStop, { status: 200, body: { ok: true, outcome: "already-stopped" } });
    await assert.rejects(stat(join(rustDir, "messages.db")), { code: "ENOENT" });
  }
  if (device) {
    await checkPairedStream(rust.url, JSON.parse(device.stdout));
    return;
  }
  if (replyRedaction) {
    await Promise.all([
      checkReplyRedaction({ ...upstream, owner }, safeShape),
      checkReplyRedaction({ ...rust, owner }, sample(`«redacted ${shapeKey.length} chars» ••••••`), authValue),
    ]);
    return;
  }
  if (discoveryRace) {
    await inspectDiscoveryRace({ ...rust, owner });
    return;
  }
  if (stopFault) {
    await stopWithFailedSettlement({ ...rust, owner });
    return;
  }
  if (scenario === "failure-digest-fault") {
    await inspectRunningFailure({ ...rust, owner }, rustConfig.gate);
    return;
  }
  if (scenario !== "success") {
    const observed = await Promise.allSettled([
      observe({ ...upstream, owner }, nodeConfig.gate, nodeDir, () => startNode(children, nodeDir, owner), "fixture turn failed"),
      observe({ ...rust, owner }, rustConfig.gate, rustDir, () => startRust(children, rustDir, owner, {
        OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: process.env.PATH,
      }, dispatchBinary), "Claude turn failed."),
    ]);
    assert.deepEqual(observed.map(({ status }) => status), ["fulfilled", "fulfilled"],
      observed.map((result) => result.reason?.stack ?? JSON.stringify(result.value)).join("\n"));
    if (scenario === "discovery-failure") {
      assert.deepEqual(observed[0].value.events.map(({ type }) => type), [
        "turn.started", "runtime.error", "turn.completed",
      ]);
    }
    if (scenario === "shutdown") {
      const answer = { text: observed[0].value.answerAtExit.text, turnTerminal: undefined, turnSucceeded: undefined };
      assert.deepEqual(observed[0].value, {
        noticesAtExit: [], reopenedNotices: [], answerAtExit: answer, answerReopened: answer,
      }, "pinned Node resumes a coordinator-held turn: no notice at shutdown");
      const notice = [{ name: "error: turn interrupted — OpenMausBot restarted", nameCode: "chat.notice.restartInterrupted", ok: false }];
      const settledAnswer = { text: answer.text, turnTerminal: true, turnSucceeded: false };
      assert.deepEqual(observed[1].value, {
        noticesAtExit: notice, reopenedNotices: notice, answerAtExit: settledAnswer, answerReopened: settledAnswer,
      }, "deliberate deviation 'Node resumes a turn cut by a restart; Rust does not': Rust settles it as interrupted");
      return;
    }
    assert.deepEqual(observed[1].value, observed[0].value);
    return;
  }
  const [, [fresh, resumed]] = await Promise.all([
    sendAndRead({ ...upstream, owner }, nodeConfig.log),
    sendAndRead({ ...rust, owner }, rustConfig.log, join(rustDir, "registry.db")),
  ]);
  const sessionId = fresh[fresh.indexOf("--session-id") + 1];
  assert.ok(sessionId);
  assert.ok(resumed?.includes("--resume"));
  assert.equal(resumed[resumed.indexOf("--resume") + 1], sessionId);
  await waitForExit(rust.child, { signal: "SIGTERM" });
  await mkdir(join(rustDir, "tmp"), { recursive: true });
  const reopened = await startNode(children, rustDir, owner);
  const page = await call({ ...reopened, owner }, "GET", historyPath);
  assert.equal(page.status, 200, JSON.stringify(page.body));
  assert.deepEqual(exchange(page.body.messages), expected);
  const rollbackStream = await eventsFor({ ...reopened, owner });
  const rollback = await call({ ...reopened, owner }, "POST", path, {
    threadId: thread, text: "Confirm the rollback resumes.", sendId: randomUUID(),
  });
  assert.equal(rollback.status, 202, JSON.stringify(rollback.body));
  const { event: rollbackStarted } = await rollbackStream.until((frame) => frame.kind === "runtime"
    && frame.event.type === "turn.started" && frame.event.threadId === thread);
  const { event: rollbackCompleted } = await rollbackStream.until((frame) => frame.kind === "runtime"
    && frame.event.type === "turn.completed" && frame.event.turnId === rollbackStarted.turnId);
  assert.equal(rollbackCompleted.ok, true, JSON.stringify(rollbackCompleted));
  rollbackStream.close();
  const rollbackTurns = (await readFile(rustConfig.log, "utf8")).trim().split("\n").map(JSON.parse)
    .filter(({ argv }) => argv.includes("--session-id") || argv.includes("--resume"));
  const rolledBack = rollbackTurns.at(-1).argv;
  assert.equal(rollbackTurns.length, 3, JSON.stringify(rollbackTurns));
  assert.equal(rolledBack[rolledBack.indexOf("--resume") + 1], sessionId, JSON.stringify(rolledBack));
  for (const [dir, log] of [[nodeDir, nodeConfig.log], [rustDir, rustConfig.log]]) {
    const launches = (await readFile(log, "utf8")).trim().split("\n").map(JSON.parse)
      .filter(({ argv }) => argv.includes("--session-id") || argv.includes("--resume")).length;
    const folder = join(dir, "task-workspaces", bot, thread);
    const registry = new DatabaseSync(join(dir, "registry.db"), { readOnly: true });
    try {
      const { record } = registry.prepare("SELECT record FROM threads WHERE owner_kind = 'bot' AND owner_id = ? AND thread_id = ?").get(bot, thread);
      assert.equal(JSON.parse(record).cwd, folder);
    } finally {
      registry.close();
    }
    assert.equal((await stat(folder)).mode & 0o777, 0o700);
    const folders = (await readFile(log + ".cwd", "utf8")).trim().split("\n");
    assert.ok(launches > 0);
    assert.deepEqual(folders, Array(launches).fill(await realpath(folder)));
  }

  async function checkReplyRedaction(server, publicText, held) {
    const stream = await eventsFor(server);
    const accepted = await call(server, "POST", path, { threadId: thread, text, sendId: randomUUID() });
    assert.equal(accepted.status, 202);
    const { event: started } = await stream.until((frame) => frame.kind === "runtime"
      && frame.event.type === "turn.started" && frame.event.threadId === thread);
    const { event: completed } = await stream.until((frame) => frame.kind === "runtime"
      && frame.event.type === "turn.completed" && frame.event.turnId === started.turnId);
    assert.equal(completed.ok, true);
    const output = stream.frames.find((frame) => frame.kind === "runtime" && frame.event.turnId === started.turnId
      && frame.event.type === "item.completed" && frame.event.itemType === "assistant_text");
    assert.equal(output?.event.text, publicText);
    const firstReply = await stream.until((frame) => frame.kind === "message" && frame.threadId === thread
      && frame.message.role === "bot" && frame.message.kind === "text" && frame.message.turnId === started.turnId);
    assert.equal(firstReply.message.text, publicText);
    const digest = await stream.until((frame) => frame.kind === "message" && frame.threadId === thread
      && frame.message.kind === "digest" && frame.message.turnId === started.turnId);
    assert.ok(!JSON.stringify(digest).includes(shapeKey), "digest exposes the shaped credential");
    if (held) {
      const isDelta = (frame) => frame.kind === "runtime" && frame.event.turnId === started.turnId
        && frame.event.type === "content.delta" && frame.event.streamKind === "assistant_text";
      const deltas = stream.frames.filter(isDelta);
      const streamed = deltas.map(({ event }) => event.delta).join("");
      assert.ok(shapeKey.length > streamChunkSize, "the fixture key must span multiple CLI chunks");
      assert.ok(deltas.length > 1);
      assert.ok(!streamed.includes(envelopeBody), "live deltas expose a private coordinator envelope");
      assert.ok(streamed.startsWith("Visible text "), "the live reply lost the text before the credential");
      assert.ok(streamed.endsWith(" after the credential"), "the live reply lost the text after the envelope");
      assert.ok(!streamed.includes(shapeKey), "live deltas expose a generic key split across CLI chunks");
      assert.ok(!streamed.includes(held), "live deltas expose the split held credential");
      assert.equal(streamed, sample("•••••• ••••••"));
      const { cursor } = await stream.until((frame) => frame.kind === "hello");
      const replay = await eventsFor(server, cursor);
      const hello = await replay.until((frame) => frame.kind === "hello");
      assert.equal(hello.resumed, true);
      await replay.until((frame) => frame.kind === "runtime" && frame.event.eventId === completed.eventId);
      assert.deepEqual(replay.frames.filter(isDelta), deltas);
      assert.ok(!JSON.stringify(digest).includes(held), "digest exposes the held credential");
      const database = new DatabaseSync(join(rustDir, "messages.db"), { readOnly: true });
      try {
        const stored = database.prepare("SELECT json FROM messages WHERE thread_id = ? AND id = ?")
          .get(thread, firstReply.message.id);
        assert.equal(JSON.parse(stored.json).text, publicText);
      } finally {
        database.close();
      }
    }
    const history = await call(server, "GET", historyPath);
    assert.equal(history.status, 200);
    assert.equal(history.body.messages.find((row) => row.id === firstReply.message.id)?.text, publicText);
  }

  async function checkPairedStream(url, { key, token }) {
    const [{ dial }, { TRANSPORT_DIRECT }, { credentialHash, keyId, psk }, { replay }] = await Promise.all([
      importUpstream("companion/src/e2e/phone.ts"),
      importUpstream("companion/src/e2e/noise.ts"),
      importUpstream("companion/src/e2e/credentials.ts"),
      import("../../../../verification/fixtures/mobile-direct.mjs"),
    ]);
    const remoteStatic = Buffer.from(key, "base64url");
    const session = await dial({
      url: url.replace(/^http:/, "ws:") + "/v1/e2e", transportByte: TRANSPORT_DIRECT,
      remoteStatic, psk: psk(credentialHash(token), keyId(remoteStatic)), app: "OpenMausBot",
    });
    try {
      const snapshot = await http(session, "GET", SNAPSHOT, { token });
      assert.equal(snapshot.status, 200, snapshot.body.toString());
      const { cursor } = json(snapshot);
      const sent = await http(session, "POST", path, {
        token, headers: { "content-type": "application/json" },
        body: JSON.stringify({ threadId: thread, text, sendId: randomUUID() }),
      });
      assert.equal(sent.status, 202, sent.body.toString());
      const partial = await replay(session, token, cursor, (frame) => frame.kind === "runtime"
        && frame.event.threadId === thread && frame.event.type === "content.delta"
        && frame.event.streamKind === "assistant_text");
      const { event: delta } = partial.at(-1);
      assert.equal(delta.delta, reply);
      assert.match(delta.itemId, /^text-[\w-]+$/);
      const requestId = json(sent).message.id;
      const pending = await http(session, "GET", historyPath, { token });
      assert.equal(pending.status, 200, pending.body.toString());
      assert.equal(json(pending).messages.find((row) => row.id === requestId)?.requestPending, true);
      await writeFile(rustConfig.gate, "finish");
      const frames = await replay(session, token, cursor, (frame) => frame.kind === "runtime"
        && frame.event.turnId === delta.turnId && frame.event.type === "turn.completed");
      assert.equal(frames.at(-1).event.ok, true);
      const completed = frames.find((frame) => frame.kind === "runtime" && frame.event.itemId === delta.itemId
        && frame.event.type === "item.completed");
      const stored = frames.find((frame) => frame.kind === "message" && frame.message.itemId === delta.itemId);
      assert.equal(completed?.event.text, reply);
      assert.equal(stored?.message.text, reply);
      assert.ok(frames.indexOf(completed) < frames.indexOf(stored));
      const settled = await http(session, "GET", historyPath, { token });
      assert.equal(settled.status, 200, settled.body.toString());
      assert.equal(json(settled).messages.find((row) => row.id === stored.message.id)?.itemId, delta.itemId);
    } finally {
      session.shutdown();
    }
  }

  function observe(server, gate, dir, restart, failureText) {
    if (scenario === "failure-no-reply") return inspectRunningFailure(server, undefined, failureText);
    if (scenario === "shutdown") return shutdownAndRestart(server, dir, restart);
    if (scenario === "stop") return stopAndFail(server, gate, failureText);
    return discoveryFailure(server);
  }

  async function inspectDiscoveryRace(server) {
    const stream = await eventsFor(server);
    const accepted = await call(server, "POST", path, { threadId: thread, text, sendId: randomUUID() });
    assert.equal(accepted.status, 202, JSON.stringify(accepted.body));
    const requestId = accepted.body.message.id;
    await waitFor(async () => stat(rustConfig.gate + "-ready").then(() => true, () => false), 5_000);
    if (scenario === "read-ack") {
      const read = await call(server, "POST", `/api/bots/${bot}/read`, { threadId: thread, reason: "seen" });
      assert.equal(read.status, 200, JSON.stringify(read.body));
      const registry = new DatabaseSync(join(rustDir, "registry.db"), { readOnly: true });
      try {
        const { record } = registry.prepare("SELECT record FROM threads WHERE owner_kind = 'bot' AND owner_id = ? AND thread_id = ?").get(bot, thread);
        assert.equal(JSON.parse(record).lastReadMessageId, requestId);
      } finally {
        registry.close();
      }
    } else {
      const config = { instances: rustConfig.instances, defaultApprovalMode: "auto" };
      await writeFile(join(rustDir, "config.json"), JSON.stringify(config));
    }
    await writeFile(rustConfig.gate, "continue");
    const terminal = await stream.until((frame) => scenario === "read-ack"
      ? frame.kind === "runtime" && frame.event.threadId === thread && frame.event.type === "turn.completed"
      : frame.kind === "message" && frame.threadId === thread && frame.message.parentId === requestId
        && frame.message.kind === "activity" && frame.message.tool?.ok === false);
    const page = await call(server, "GET", historyPath);
    assert.equal(page.status, 200, JSON.stringify(page.body));
    const request = page.body.messages.find((row) => row.id === requestId);
    const answer = page.body.messages.find((row) => row.requestMessageId === requestId && row.text === reply);
    const launches = (await readFile(rustConfig.log, "utf8").catch((error) => {
      if (error.code === "ENOENT") return "";
      throw error;
    })).trim().split("\n").filter(Boolean).map(JSON.parse);
    const turns = launches.filter(({ argv }) => argv.includes("--session-id") || argv.includes("--resume"));
    if (scenario === "read-ack") {
      assert.equal(terminal.event.ok, true);
      assert.ok(!request.requestPending);
      assert.equal(answer?.turnSucceeded, true);
      assert.equal(turns.length, 1);
      assert.ok(stream.frames.some((frame) => frame.kind === "runtime" && frame.event.threadId === thread
        && frame.event.type === "content.delta"));
    } else {
      assert.equal(request.requestPending, true);
      assert.equal(answer, undefined);
      assert.equal(turns.length, 0);
      assert.equal(terminal.message.parentId, requestId);
    }
    const snapshot = await call(server, "GET", SNAPSHOT);
    assert.equal(snapshot.status, 200, JSON.stringify(snapshot.body));
    const task = snapshot.body.bots.find((row) => row.id === bot).tasks.find((row) => row.threadId === thread);
    assert.equal(task.busy, false);
    t.diagnostic(JSON.stringify({ scenario, requestId, turns: turns.length, busy: task.busy }));
  }

  async function inspectRunningFailure(server, gate, failureText) {
    const stream = await eventsFor(server);
    const accepted = await call(server, "POST", path, { threadId: thread, text, sendId: randomUUID() });
    assert.equal(accepted.status, 202, JSON.stringify(accepted.body));
    const requestId = accepted.body.message.id;
    const { event: started } = await stream.until((frame) => frame.kind === "runtime"
      && frame.event.type === "turn.started" && frame.event.threadId === thread);
    const rows = async () => {
      const response = await call(server, "GET", historyPath);
      assert.equal(response.status, 200, JSON.stringify(response.body));
      return response.body.messages.slice(response.body.messages.findIndex((row) => row.id === requestId));
    };
    let committed;
    if (gate) {
      await waitFor(async () => {
        committed = (await rows()).find((row) => row.turnId === started.turnId && row.text === reply);
        return committed !== undefined;
      }, 3_000);
      const database = new DatabaseSync(join(rustDir, "messages.db"));
      try {
        database.exec(`CREATE TRIGGER reject_failure_digest BEFORE INSERT ON messages
          WHEN NEW.kind = 'digest'
          BEGIN SELECT RAISE(ABORT, 'fixture rejected failure digest'); END;`);
      } finally {
        database.close();
      }
      await writeFile(gate, "fail");
    }
    const { event: completed } = await stream.until((frame) => frame.kind === "runtime"
      && frame.event.type === "turn.completed" && frame.event.turnId === started.turnId).catch(async (error) => {
      throw new Error(`Running failure did not complete. History ${JSON.stringify(await rows())}`, { cause: error });
    });
    const history = await rows();
    t.diagnostic(JSON.stringify({ completed, rows: history }));
    assert.equal(completed.ok, false);
    const [request] = history;
    assert.equal(request.id, requestId);
    assert.equal(request.requestPending, true);
    assert.equal(request.requestCancelled, undefined);
    if (gate) {
      assert.deepEqual(history[1], committed);
      assert.ok(history.some((row) => row.turnId === started.turnId && row.parentId === committed.id
        && row.requestMessageId === requestId && row.kind === "text"));
      assert.ok(history.every((row) => row.kind !== "digest"));
      return;
    }
    assert.deepEqual(history.map(({ kind }) => kind), ["text", "activity", "digest"]);
    const [, activity, digestRow] = history;
    assert.equal(activity.parentId, requestId);
    assert.equal(activity.requestMessageId, requestId);
    assert.equal(activity.tool.ok, false);
    assert.equal(digestRow.parentId, activity.id);
    assert.equal(digestRow.requestMessageId, undefined);
    assert.equal(digestRow.turnId, started.turnId);
    assert.equal(digestRow.turnSucceeded, false);
    assert.deepEqual({
      reply: digestRow.digest.reply,
      tools: digestRow.digest.tools,
      memory: digestRow.digest.memory,
      toolCalls: digestRow.digest.toolCalls,
      hookCoverage: digestRow.digest.hookCoverage,
      usage: digestRow.digest.usage,
    }, { reply: "", tools: [], memory: [], toolCalls: 0, hookCoverage: "none", usage: undefined });
    assert.equal(activity.tool.name, `error: ${digestRow.digest.error}`);
    if (failureText === "Claude turn failed.") {
      assert.equal(digestRow.digest.error, failureText);
    } else {
      assert.match(digestRow.digest.error, /^No conversation found with session ID: [0-9a-f-]{36}$/);
    }
    assert.equal(completed.stopReason, "error_during_execution");
    assert.equal(completed.cost, 0);
    return { stopReason: completed.stopReason, cost: completed.cost };
  }

  async function eventsFor(server, cursor) {
    const stream = await openSse(server.url + "/api/events?frames=thread", {
      [ownerHeader]: owner, "sec-fetch-site": "same-origin",
      ...(cursor && { "last-event-id": cursor }),
    });
    streams.push(stream);
    await stream.until((frame) => frame.kind === "hello");
    return stream;
  }

  async function discoveryFailure(server) {
    const stream = await eventsFor(server);
    const send = async (message) => {
      const accepted = await call(server, "POST", path, { threadId: thread, text: message, sendId: randomUUID() });
      assert.equal(accepted.status, 202, JSON.stringify(accepted.body));
      return accepted.body.message.id;
    };
    const firstId = await send(text);
    const { message: failure } = await stream.until((frame) => frame.kind === "message"
      && frame.threadId === thread && frame.message.kind === "activity" && frame.message.tool?.ok === false);
    const nextId = await send(followup);
    const fence = await stream.until((frame) => frame.kind === "message"
      && frame.threadId === thread && frame.message.id === nextId);
    const events = stream.frames.slice(0, stream.frames.indexOf(fence)).filter((frame) => frame.kind === "runtime"
      && frame.event.threadId === thread).map(({ event }) => event);
    t.diagnostic(JSON.stringify({ discoveryFailureRuntime: events, failure }));
    return {
      events: events.map(({ type, engineStart, setup, ok, stopReason, cost }) => ({
        type, engineStart, setup, ok, stopReason, cost,
      })),
      singleTurn: new Set(events.map(({ turnId }) => turnId)).size === 1,
      activity: {
        parentMatches: failure.parentId === firstId,
        requestMatches: failure.requestMessageId === firstId,
        setup: failure.tool.setup,
        turnSucceeded: failure.turnSucceeded,
      },
    };
  }

  async function shutdownAndRestart(server, dir, restart) {
    const stream = await eventsFor(server);
    const accepted = await call(server, "POST", path, { threadId: thread, text, sendId: randomUUID() });
    assert.equal(accepted.status, 202, JSON.stringify(accepted.body));
    const userId = accepted.body.message.id;
    const { event: started } = await stream.until((frame) => frame.kind === "runtime"
      && frame.event.type === "turn.started" && frame.event.threadId === thread);
    await stream.until((frame) => frame.kind === "runtime" && frame.event.turnId === started.turnId
      && frame.event.type === "item.completed" && frame.event.itemType === "assistant_text"
      && frame.event.text === reply);
    const before = await call(server, "GET", historyPath);
    assert.equal(before.status, 200, JSON.stringify(before.body));
    const answer = before.body.messages.find((row) => row.requestMessageId === userId && row.text === reply);
    assert.ok(answer, JSON.stringify(before.body));
    const noticeCode = "chat.notice.restartInterrupted";
    assert.ok(!before.body.messages.some((row) => row.tool?.nameCode === noticeCode));
    await waitForExit(server.child, { signal: "SIGTERM", graceMs: 10_000 });
    stream.close();
    assert.equal(server.child.exitCode, 0, String(server.child.signalCode));
    const database = new DatabaseSync(join(dir, "messages.db"), { readOnly: true });
    let rows;
    try {
      rows = database.prepare("SELECT json FROM messages WHERE thread_id = ? ORDER BY rowid")
        .all(thread).map(({ json }) => JSON.parse(json));
    } finally {
      database.close();
    }
    const user = rows.find((row) => row.id === userId);
    const notices = rows.filter((row) => row.tool?.nameCode === noticeCode);
    t.diagnostic(JSON.stringify({ shutdownRows: rows.slice(rows.findIndex((row) => row.id === userId)) }));
    assert.equal(user?.requestPending, true);
    assert.equal(user.requestCancelled, undefined);
    assert.equal(rows.find((row) => row.id === answer.id)?.text, reply);
    const resumed = await restart();
    const page = await call({ ...resumed, owner }, "GET", historyPath);
    assert.equal(page.status, 200, JSON.stringify(page.body));
    const reopened = page.body.messages.slice(page.body.messages.findIndex((row) => row.id === userId));
    t.diagnostic(JSON.stringify({ reopenedRows: reopened }));
    assert.equal(page.body.messages.find((row) => row.id === answer.id)?.text, reply);
    const settled = (row) => ({ text: row?.text, turnTerminal: row?.turnTerminal, turnSucceeded: row?.turnSucceeded });
    return {
      noticesAtExit: notices.map(({ tool }) => tool),
      reopenedNotices: reopened.filter((row) => row.kind === "activity").map(({ tool }) => tool),
      answerAtExit: settled(rows.find((row) => row.id === answer.id)),
      answerReopened: settled(page.body.messages.find((row) => row.id === answer.id)),
    };
  }

  async function stopAndFail(server, gate, failureText) {
    const stream = await eventsFor(server);
    const interruptPath = `/api/bots/${bot}/interrupt`;
    const start = async (message, priorTurnId) => {
      const payload = { threadId: thread, text: message, sendId: randomUUID() };
      const accepted = await call(server, "POST", path, payload);
      assert.equal(accepted.status, 202, JSON.stringify(accepted.body));
      const { event } = await stream.until((frame) => frame.kind === "runtime"
        && frame.event.type === "turn.started" && frame.event.threadId === thread
        && frame.event.turnId !== priorTurnId);
      return { event, messageId: accepted.body.message.id };
    };
    const settle = async ({ event: started, messageId }) => {
      const { event: completed } = await stream.until((frame) => frame.kind === "runtime"
        && frame.event.type === "turn.completed" && frame.event.turnId === started.turnId);
      const events = stream.frames.filter((frame) => frame.kind === "runtime"
        && frame.event.turnId === started.turnId).map(({ event }) => event);
      assert.ok(events.indexOf(started) < events.indexOf(completed), JSON.stringify(events));
      let history;
      await waitFor(async () => {
        const page = await call(server, "GET", historyPath);
        assert.equal(page.status, 200, JSON.stringify(page.body));
        history = page.body.messages;
        const user = history.find((row) => row.id === messageId);
        if (completed.stopReason === "interrupted") return user?.requestCancelled === true;
        return user?.requestPending === true
          && history.some((row) => row.turnId === started.turnId && row.turnTerminal && row.turnSucceeded === false)
          && history.some((row) => row.kind === "activity" && row.tool?.ok === false
            && row.requestMessageId === messageId)
          && history.some((row) => row.kind === "digest" && row.turnId === started.turnId);
      }, 2_000).catch((error) => {
        throw new Error(`Unsettled message ${messageId}. Terminal ${JSON.stringify(completed)}. History ${JSON.stringify(history)}`, { cause: error });
      });
      return { ok: completed.ok, stopReason: completed.stopReason };
    };
    const first = await start(text);
    const exact = await call(server, "POST", interruptPath, { threadId: thread, turnId: first.event.turnId });
    assert.equal(exact.status, 200, JSON.stringify(exact.body));
    assert.deepEqual(exact.body, { ok: true });
    const patch = await stream.until((frame) => frame.kind === "message.patch" && frame.threadId === thread
      && frame.message.id === first.messageId && frame.message.requestCancelled === true);
    const completion = await stream.until((frame) => frame.kind === "runtime" && frame.event.type === "turn.completed"
      && frame.event.turnId === first.event.turnId);
    assert.ok(stream.frames.indexOf(patch) < stream.frames.indexOf(completion));
    const afterStop = await call(server, "GET", historyPath);
    assert.equal(afterStop.status, 200, JSON.stringify(afterStop.body));
    const cancelled = afterStop.body.messages.find((row) => row.id === first.messageId);
    assert.equal(cancelled?.requestCancelled, true);
    assert.equal(cancelled.requestPending, true);
    const stopped = await settle(first);
    assert.deepEqual(stopped, { ok: false, stopReason: "interrupted" });
    const second = await start(followup, first.event.turnId);
    const stale = await call(server, "POST", interruptPath, { threadId: thread, turnId: first.event.turnId });
    assert.equal(stale.status, 200, JSON.stringify(stale.body));
    assert.deepEqual(stale.body, { ok: true, outcome: "already-stopped" });
    const committed = (rows) => rows.filter((row) => row.turnId === second.event.turnId
      && row.role === "bot" && row.kind === "text");
    let before;
    await waitFor(async () => {
      const page = await call(server, "GET", historyPath);
      assert.equal(page.status, 200, JSON.stringify(page.body));
      [before] = committed(page.body.messages);
      return before !== undefined;
    }, 3_000);
    assert.equal(before.text, reply);
    assert.equal(before.requestMessageId, second.messageId);
    assert.ok(!before.turnTerminal);
    assert.ok(!stream.frames.some((frame) => frame.kind === "runtime" && frame.event.type === "turn.completed"
      && frame.event.turnId === second.event.turnId));
    await writeFile(gate, "fail");
    const failed = await settle(second);
    assert.deepEqual(failed, { ok: false, stopReason: "error" });
    const page = await call(server, "GET", historyPath);
    assert.equal(page.status, 200, JSON.stringify(page.body));
    assert.equal(page.body.messages.find((row) => row.id === first.messageId)?.requestCancelled, true);
    assert.equal(page.body.messages.find((row) => row.id === second.messageId)?.requestCancelled, undefined);
    const settled = committed(page.body.messages);
    assert.equal(settled.length, 2, JSON.stringify(settled));
    assert.deepEqual(settled[0], before);
    assert.equal(settled[1].parentId, before.id);
    assert.equal(settled[1].requestMessageId, second.messageId);
    assert.ok(settled[1].text.startsWith("reply to: "));
    assert.ok(settled[1].text.endsWith(followup));
    t.diagnostic(JSON.stringify({ exact: exact.body, stale: stale.body, stopped, failed }));
    const rows = page.body.messages.slice(page.body.messages.findIndex((row) => row.id === second.messageId));
    t.diagnostic(JSON.stringify({ failedTurnRows: rows }));
    assert.deepEqual(rows.map(({ kind }) => kind), ["text", "text", "text", "activity", "digest"]);
    const [request, firstReply, terminal, activity, digestRow] = rows;
    assert.equal(firstReply.parentId, request.id);
    assert.equal(terminal.turnTerminal, true);
    assert.equal(terminal.turnSucceeded, false);
    assert.ok(Number.isFinite(terminal.turnCompletedAt));
    assert.equal(activity.parentId, terminal.id);
    assert.equal(activity.requestMessageId, request.id);
    assert.equal(activity.turnId, undefined);
    assert.deepEqual(activity.tool, { name: `error: ${failureText}`, ok: false });
    assert.equal(digestRow.parentId, activity.id);
    assert.equal(digestRow.requestMessageId, request.id);
    assert.equal(digestRow.turnId, second.event.turnId);
    assert.equal(digestRow.turnSucceeded, false);
    const { digest } = digestRow;
    assert.equal(digest.turnId, second.event.turnId);
    assert.equal(digest.botId, bot);
    assert.equal(digest.threadId, thread);
    assert.equal(digest.error, failureText);
    const flat = terminal.text.replace(/\s+/g, " ").trim();
    const sentenceEnd = flat.search(/[.!?](\s|$)/);
    assert.equal(digest.reply, (sentenceEnd === -1 ? flat : flat.slice(0, sentenceEnd + 1)).slice(0, 200));
    assert.deepEqual(digest.tools, []);
    assert.equal(digest.toolCalls, 0);
    assert.deepEqual(digest.memory, []);
    assert.equal(digest.hookCoverage, "none");
    assert.deepEqual(digest.usage, { input: 12, output: 5, cachedInput: 2, costUsd: null });
    return { stopped, failed };
  }

  async function stopWithFailedSettlement(server) {
    let stream = await eventsFor(server);
    const accepted = await call(server, "POST", path, { threadId: thread, text, sendId: randomUUID() });
    assert.equal(accepted.status, 202, JSON.stringify(accepted.body));
    const userId = accepted.body.message.id;
    const { event: started } = await stream.until((frame) => frame.kind === "runtime"
      && frame.event.type === "turn.started" && frame.event.threadId === thread);
    await stream.until((frame) => frame.kind === "runtime" && frame.event.turnId === started.turnId
      && frame.event.type === "item.completed" && frame.event.text === reply);
    const stopPath = `/api/bots/${bot}/interrupt`;
    const stop = () => call(server, "POST", stopPath, { threadId: thread, turnId: started.turnId });
    const database = new DatabaseSync(join(rustDir, "messages.db"));
    try {
      database.exec(`CREATE TRIGGER reject_stop_digest BEFORE INSERT ON messages
        WHEN NEW.kind = 'digest'
        BEGIN SELECT RAISE(ABORT, 'fixture rejected stop digest'); END;`);
      const unconfirmed = scenario === "stop-unconfirmed" || scenario === "stop-moved-leaf";
      if (unconfirmed) {
        database.exec(`CREATE TRIGGER reject_runner_exit BEFORE UPDATE ON command_receipts
          WHEN NEW.kind = 'rust.claude.stop.pending'
          BEGIN SELECT RAISE(ABORT, 'fixture rejected Stop exit confirmation'); END;`);
      }
      const result = await stop();
      t.diagnostic(JSON.stringify({ failedStopSettlement: result }));
      assert.equal(result.status, 503, JSON.stringify(result.body));
      const stored = JSON.parse(database.prepare("SELECT json FROM messages WHERE thread_id = ? AND id = ?")
        .get(thread, userId).json);
      assert.equal(stored.requestCancelled, true);
      assert.equal(stored.requestPending, true);
      const snapshot = await call(server, "GET", SNAPSHOT);
      assert.equal(snapshot.status, 200, JSON.stringify(snapshot.body));
      const task = snapshot.body.bots.find((row) => row.id === bot).tasks.find((row) => row.threadId === thread);
      assert.equal(task.busy, false);
      assert.equal(task.activity, "idle");
      const terminal = (frame) => frame.kind === "runtime" && frame.event.type === "turn.completed"
        && frame.event.turnId === started.turnId;
      const { event } = await stream.until(terminal);
      assert.equal(event.stopReason, "interrupted");
      const restart = scenario !== "stop-fault";
      const switchback = scenario === "stop-switchback";
      const alreadyTerminal = scenario === "stop-terminal";
      let newerRequest;
      if (restart) {
        stream.close();
        await waitForExit(server.child, { signal: "SIGKILL" });
        assert.equal(server.child.signalCode, "SIGKILL");
        if (alreadyTerminal) {
          const update = database.prepare(`UPDATE messages SET json = json_set(json,
            '$.turnTerminal', json('true'), '$.turnSucceeded', json('true'))
            WHERE thread_id = ? AND role = 'bot' AND kind = 'text' AND json_extract(json, '$.turnId') = ?`)
            .run(thread, started.turnId);
          assert.equal(update.changes, 1);
        }
        if (switchback) {
          database.exec("DROP TRIGGER reject_stop_digest");
          await mkdir(join(rustDir, "tmp"), { recursive: true });
          await writeFile(join(rustDir, "config.json"), JSON.stringify({ instances: nodeConfig.instances }));
          await writeFile(nodeConfig.gate, "finish");
          const node = { ...await startNode(children, rustDir, owner), owner };
          const reopened = await call(node, "GET", historyPath);
          assert.equal(reopened.status, 200, JSON.stringify(reopened.body));
          assert.equal(reopened.body.messages.find(({ id }) => id === userId)?.requestCancelled, true);
          const accepted = await call(node, "POST", path, { threadId: thread, text: followup, sendId: randomUUID() });
          assert.equal(accepted.status, 202, JSON.stringify(accepted.body));
          newerRequest = accepted.body.message.id;
          await waitFor(async () => {
            const history = await call(node, "GET", historyPath);
            return history.body.messages?.some((row) => row.id === newerRequest && row.requestPending === false);
          }, 5_000);
          await waitForExit(node.child, { signal: "SIGTERM" });
          assert.equal(node.child.exitCode, 0, String(node.child.signalCode));
        }
        server = { ...await startRust(children, rustDir, owner, {
          OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: process.env.PATH,
        }, dispatchBinary), owner };
        stream = await eventsFor(server);
      }
      if (newerRequest || alreadyTerminal) {
        const before = await call(server, "GET", historyPath);
        assert.equal(before.status, 200, JSON.stringify(before.body));
        if (newerRequest) {
          assert.ok(before.body.messages.some(({ id }) => id === newerRequest));
        } else {
          assert.equal(before.body.messages.find((row) => row.turnId === started.turnId && row.text === reply)?.turnSucceeded, true);
        }
        assert.deepEqual((await stop()).body, { ok: true, outcome: "already-stopped" });
        assert.deepEqual((await call(server, "GET", historyPath)).body, before.body);
        assert.equal(database.prepare("SELECT count(*) AS pending FROM command_receipts WHERE kind = ? AND key = ?")
          .get("rust.claude.stop.pending", thread).pending, 0);
        return;
      }
      assert.equal((await stop()).status, 503);
      const stale = await call(server, "POST", stopPath, { threadId: thread, turnId: randomUUID() });
      assert.deepEqual(stale.body, { ok: true, outcome: "already-stopped" });
      assert.equal((await call(server, "POST", path, { threadId: thread, text: followup })).status, 409);

      database.exec("DROP TRIGGER reject_stop_digest");
      if (unconfirmed) {
        const moved = scenario === "stop-moved-leaf";
        database.exec("DROP TRIGGER reject_runner_exit");
        if (moved) {
          const update = database.prepare(`UPDATE thread_state SET active_leaf_id =
            (SELECT json_extract(json, '$.parentId') FROM messages WHERE thread_id = ? AND id = ?)
            WHERE thread_id = ?`).run(thread, userId, thread);
          assert.equal(update.changes, 1);
        }
        const next = await call(server, "POST", path, { threadId: thread, text: followup, sendId: randomUUID() });
        assert.equal(next.status, 202, JSON.stringify(next.body));
        assert.equal(database.prepare("SELECT count(*) AS pending FROM command_receipts WHERE kind = ? AND key = ?")
          .get("rust.claude.stop.pending", thread).pending, 0);
        const history = await call(server, "GET", historyPath);
        assert.equal(history.status, 200, JSON.stringify(history.body));
        const rows = history.body.messages.filter((row) => row.turnId === started.turnId);
        assert.equal(rows.filter((row) => row.kind === "digest").length, moved ? 0 : 1);
        assert.equal(rows.filter((row) => row.kind === "activity" && row.tool?.name?.startsWith("stopped:")).length, moved ? 0 : 1);
        return;
      }
      const recovered = await stop();
      assert.equal(recovered.status, 200, JSON.stringify(recovered.body));
      assert.deepEqual(recovered.body, { ok: true });
      await stream.until((frame) => frame.kind === "message" && frame.threadId === thread
        && frame.message.kind === "digest" && frame.message.turnId === started.turnId);
      assert.equal(stream.frames.filter(terminal).length, restart ? 0 : 1);
      const history = await call(server, "GET", historyPath);
      assert.equal(history.status, 200, JSON.stringify(history.body));
      const rows = history.body.messages.filter((row) => row.turnId === started.turnId);
      assert.equal(rows.find((row) => row.text === reply)?.turnSucceeded, false);
      assert.equal(rows.filter((row) => row.kind === "activity" && row.tool?.name?.startsWith("stopped:")).length, 1);
      assert.equal(rows.filter((row) => row.kind === "digest").length, 1);
      assert.deepEqual((await stop()).body, { ok: true, outcome: "already-stopped" });
      const launches = (await readFile(rustConfig.log, "utf8")).trim().split("\n").map(JSON.parse);
      assert.equal(launches.filter(({ argv }) => argv.includes("--session-id")).length, 1);
    } finally {
      database.close();
    }
  }
}

for (const mode of ["seed-conversation-writes", "seed"]) {
  test(`desktop HTTP dispatches and resumes plain Claude (${mode})`, {
    skip: process.platform === "win32", timeout: 45_000,
  }, (t) => verifyClaudeDispatch(t, mode));
}

test("desktop HTTP exact and stale Stop preserve Claude turn ownership and failure settlement", {
  skip: process.platform === "win32", timeout: 45_000,
}, (t) => verifyClaudeDispatch(t, "seed-conversation-writes", "stop"));

test("desktop HTTP CLI discovery failure matches pinned runtime events", {
  skip: process.platform === "win32", timeout: 45_000,
}, (t) => verifyClaudeDispatch(t, "seed-conversation-writes", "discovery-failure"));

for (const scenario of ["read-ack", "config-change"]) {
  test(`Claude discovery race preserves launch validation (${scenario})`, {
    skip: process.platform === "win32", timeout: 30_000,
  }, (t) => verifyClaudeDispatch(t, "seed-conversation-writes", scenario));
}

test("graceful shutdown keeps committed Claude output; Node resumes the turn, Rust settles it as interrupted (deliberate deviation)", {
  skip: process.platform === "win32", timeout: 45_000,
}, (t) => verifyClaudeDispatch(t, "seed-conversation-writes", "shutdown"));

test("Claude Stop persists cancellation even when terminal settlement fails", {
  skip: process.platform === "win32", timeout: 45_000,
}, (t) => verifyClaudeDispatch(t, "seed-conversation-writes", "stop-fault"));

test("Claude Stop retries unfinished settlement after a backend crash", {
  skip: process.platform === "win32", timeout: 45_000,
}, (t) => verifyClaudeDispatch(t, "seed-conversation-writes", "stop-restart"));

test("Claude Stop leaves newer pinned Node writes intact after switchback", {
  skip: process.platform === "win32", timeout: 45_000,
}, (t) => verifyClaudeDispatch(t, "seed-conversation-writes", "stop-switchback"));

for (const [name, scenario] of [
  ["confirms an unconfirmed runner exit on the next send after a restart", "stop-unconfirmed"],
  ["drops a stale Stop receipt once the branch has moved", "stop-moved-leaf"],
]) {
  test(`Claude ${name}`, {
    skip: process.platform === "win32", timeout: 45_000,
  }, (t) => verifyClaudeDispatch(t, "seed-conversation-writes", scenario));
}

test("Claude Stop preserves a reply already marked terminal on disk", {
  skip: process.platform === "win32", timeout: 45_000,
}, (t) => verifyClaudeDispatch(t, "seed-conversation-writes", "stop-terminal"));

test("running Claude failure before any committed reply", {
  skip: process.platform === "win32", timeout: 45_000,
}, (t) => verifyClaudeDispatch(t, "seed-conversation-writes", "failure-no-reply"));

test("running Claude failure after committed reply when SQLite rejects its digest", {
  skip: process.platform === "win32", timeout: 45_000,
}, (t) => verifyClaudeDispatch(t, "seed-conversation-writes", "failure-digest-fault"));

test("paired Claude text keeps its item identity before and after settlement", {
  skip: process.platform === "win32", timeout: 45_000,
}, (t) => verifyClaudeDispatch(t, "seed-conversation-writes", "paired-stream"));

test("Claude masks persisted credentials and holds split launch secrets out of live text", {
  skip: process.platform === "win32", timeout: 45_000,
}, (t) => verifyClaudeDispatch(t, "seed-conversation-writes", "reply-redaction"));

test("Claude discovery allows another thread to confirm its cursor", {
  skip: process.platform === "win32", timeout: 30_000,
}, async (t) => {
  const { root, children, streams } = await fixture(t, "omb-claude-concurrent-cursors-");
  const dir = join(root, "workspace");
  await mkdir(dir);
  const { bot, active, firstTask } = await seedWorkspace(dir, "seed");
  const owner = randomBytes(32).toString("base64url");
  const cli = join(root, "claude");
  const first = join(root, "first");
  const next = join(root, "next");
  const finish = join(root, "finish");
  const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
  const executable = [process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(quote).join(" ");
  await writeFile(cli, [
    "#!/bin/sh",
    'if [ "$1" = "--help" ]; then',
    `  if mkdir ${quote(first + "-ready")} 2>/dev/null; then gate=${quote(first)}`,
    `  else mkdir ${quote(next + "-ready")}; gate=${quote(next)}; fi`,
    '  while [ ! -f "$gate" ]; do sleep 0.02; done',
    "fi",
    "export FAKE_CLAUDE_MODE=slow FAKE_CLAUDE_TOOL_CALLS='[]'",
    `export FAKE_CLAUDE_SLOW_FINISH_GATE=${quote(finish)}`,
    `exec ${executable} "$@"`,
    "",
  ].join("\n"), { mode: 0o700 });
  await writeFile(join(dir, "config.json"), JSON.stringify({
    instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } },
  }));
  const rust = await startRust(children, dir, owner, {
    OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: process.env.PATH,
  }, dispatchBinary);
  const stream = await openSse(rust.url + "/api/events?frames=thread", {
    [ownerHeader]: owner, "sec-fetch-site": "same-origin",
  });
  streams.push(stream);
  await stream.until((frame) => frame.kind === "hello");

  for (const [threadId, gate] of [[active, first], [firstTask, next]]) {
    const response = await call({ ...rust, owner }, "POST", `/api/bots/${bot}/messages`, {
      threadId, text: `Concurrent fixture request for ${threadId}`, sendId: randomUUID(),
    });
    assert.equal(response.status, 202, JSON.stringify(response.body));
    await waitFor(() => stat(gate + "-ready").then(() => true, () => false), 5_000);
  }

  const registry = new DatabaseSync(join(dir, "registry.db"), { readOnly: true });
  const cursor = (threadId) => JSON.parse(registry.prepare(
    "SELECT record FROM threads WHERE owner_kind = 'bot' AND owner_id = ? AND thread_id = ?",
  ).get(bot, threadId).record).resumeCursors?.claude;
  try {
    assert.equal(cursor(active), undefined);
    assert.equal(cursor(firstTask), undefined);
    await writeFile(first, "start");
    await waitFor(() => Boolean(cursor(active)), 5_000);
    assert.equal(cursor(firstTask), undefined);
    await writeFile(next, "start");
    await waitFor(() => Boolean(cursor(firstTask)), 5_000);
    assert.notEqual(cursor(active), cursor(firstTask));
  } finally {
    registry.close();
    await writeFile(finish, "finish");
  }
  for (const threadId of [active, firstTask]) {
    const { event } = await stream.until((frame) => frame.kind === "runtime"
      && frame.event.threadId === threadId && frame.event.type === "turn.completed");
    assert.equal(event.ok, true);
  }
});

async function claudeAskRig(t, side, { config = {}, env = {}, prepare, dispatch = true, companionToken, seedMode = "seed-http", candidateBinary = dispatchBinary } = {}) {
  const { root, children, streams } = await fixture(t, `omb-claude-ask-${side}-`);
  const dir = join(root, "workspace");
  await mkdir(dir);
  const { bot, active: thread, firstTask } = await seedWorkspace(dir, seedMode);
  const owner = randomBytes(32).toString("base64url");
  const cli = join(root, "claude");
  const launches = join(root, "launches.jsonl");
  const finish = join(root, "finish");
  const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
  const executable = [process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(quote).join(" ");
  await writeFile(cli, [
    "#!/bin/sh",
    "export FAKE_CLAUDE_MODE=slow FAKE_CLAUDE_TOOL_CALLS='[]'",
    `export FAKE_CLAUDE_SLOW_FINISH_GATE=${quote(finish)}`,
    `export FAKE_CLAUDE_LAUNCHES=${quote(launches)}`,
    `export FAKE_CLAUDE_DUMP=${quote(join(root, "dump.json"))}`,
    ...Object.entries(env).map(([name, value]) => `export ${name}=${quote(value(root))}`),
    `exec ${executable} "$@"`,
    "",
  ].join("\n"), { mode: 0o700 });
  await writeFile(join(dir, "config.json"), JSON.stringify({
    ...config, instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } },
  }));
  await mkdir(join(dir, "tmp"), { recursive: true });
  if (companionToken && side === "rust") await run(process.execPath, [
    upstreamPath("backend/rust/tests/fixtures/companion-direct.mjs"), "seed-local",
  ], { env: { HOME: root, OMB_COMPANION_DIR: join(root, "companion") }, timeout: 10_000 });
  await prepare?.({ children, dir, owner, bot, thread });
  const server = side === "node"
    ? await startNode(children, dir, owner, companionToken)
    : await startRust(children, dir, owner, { OMB_CLAUDE_DISPATCH: dispatch ? "1" : "0", HOME: root, PATH: process.env.PATH, ...(companionToken ? { OMB_COMPANION_DIR: join(root, "companion") } : {}) }, candidateBinary, companionToken);
  const api = { ...server, owner };
  const stream = await openSse(server.url + "/api/events?frames=thread", { [ownerHeader]: owner, "sec-fetch-site": "same-origin" });
  streams.push(stream);
  await stream.until((frame) => frame.kind === "hello");

  const turnLaunch = async (seen, ms = 10_000) => waitFor(async () => {
    const rows = (await readFile(launches, "utf8").catch(() => "")).trim().split("\n").filter(Boolean).map(JSON.parse);
    return rows.find(({ pid, argv }) => argv.includes("stream-json") && !argv.includes("--no-session-persistence") && !seen.has(pid));
  }, ms);
  const askSocket = async (pid) => {
    const socket = await waitFor(() => new Promise((resolve) => {
      const candidate = connect(`/tmp/fake-claude-ask-${pid}.sock`);
      candidate.once("connect", () => resolve(candidate));
      candidate.once("error", () => resolve(false));
    }), 5_000);
    const lines = createInterface({ input: socket });
    const answers = new Map();
    const waiting = new Map();
    lines.on("line", (line) => {
      const answer = JSON.parse(line);
      answers.set(answer.id, answer);
      waiting.get(answer.id)?.(answer);
    });
    t.after(() => socket.destroy());
    return {
      ask: (id, tool, input) => socket.write(JSON.stringify({ t: "ask", id, tool, input }) + "\n"),
      answer: (id) => answers.get(id) ?? new Promise((resolve) => waiting.set(id, resolve)),
    };
  };
  const cardFrame = (requestId) => stream.until((frame) => frame.kind === "message" && frame.threadId === thread
    && frame.message.card?.requestId === requestId);
  const patchFrame = (messageId) => stream.until((frame) => frame.kind === "message.patch" && frame.threadId === thread
    && frame.message.id === messageId && frame.message.card?.answered !== undefined);
  const taskActivity = async () => {
    const snapshot = await call(api, "GET", SNAPSHOT);
    const row = snapshot.body.bots.find(({ id }) => id === bot);
    return { bot: row.activity, task: row.tasks.find(({ threadId }) => threadId === thread).activity };
  };
  const shape = ({ id: _id, at: _at, parentId: _parent, turnId: _turn, requestMessageId: _request, ...message }) => message;
  const runtimeShape = ({ eventId: _event, createdAt: _created, turnId: _turn, threadId, ...event }) => {
    assert.equal(threadId, thread);
    return event;
  };
  return {
    root, dir, children, bot, thread, firstTask, api, stream, finish, launches, turnLaunch, askSocket, cardFrame, patchFrame, taskActivity, shape, runtimeShape,
  };
}

async function connectFixturePhone(t, side, api, companionToken) {
  const [{ pairReferencePhone }, { credentialHash, keyId, psk }, { parseDescriptor }, { TRANSPORT_DIRECT }, { dial }] = await Promise.all([
    import("../../../../verification/fixtures/mobile-direct.mjs"),
    importUpstream("companion/src/e2e/credentials.ts"), importUpstream("companion/src/e2e/descriptor.ts"),
    importUpstream("companion/src/e2e/noise.ts"), importUpstream("companion/src/e2e/phone.ts"),
  ]);
  let phone;
  if (side === "node") {
    phone = await pairReferencePhone(t, api.url, companionToken);
  } else {
    const invitation = await call(api, "POST", "/api/companion/pairing");
    assert.equal(invitation.status, 201);
    const remoteStatic = parseDescriptor(invitation.body.e2e.descriptor).transportKey;
    const connect = (token) => dial({
      url: api.url.replace(/^http:/, "ws:") + "/v1/e2e", transportByte: TRANSPORT_DIRECT,
      remoteStatic, psk: psk(credentialHash(token), keyId(remoteStatic)), app: "OpenMausBot",
    });
    const pairing = await connect(invitation.body.token);
    try {
      const paired = await http(pairing, "POST", "/api/pair", {
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ credential: invitation.body.token, deviceName: "Android fixture" }),
      });
      assert.equal(paired.status, 201);
      phone = { token: json(paired).token, connect };
    } finally { pairing.shutdown(); }
  }
  const session = await phone.connect(phone.token);
  t.after(() => session.shutdown());
  const callPhone = async (method, path, body) => {
    const response = await http(session, method, path, {
      token: phone.token, headers: { "content-type": "application/json" },
      ...(body ? { body: JSON.stringify(body) } : {}),
    });
    return { status: response.status, body: json(response) };
  };
  return { session, token: phone.token, callPhone };
}

test("the phone receives Node's Stop label in live frames and refreshed history", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const { replay } = await import("../../../../verification/fixtures/mobile-direct.mjs");
  const results = [];
  for (const side of ["node", "rust"]) {
    const companionToken = randomBytes(32).toString("base64url");
    const { api, bot, thread, stream, shape } = await claudeAskRig(t, side, { companionToken });
    const { session, token, callPhone: phoneCall } = await connectFixturePhone(t, side, api, companionToken);
    const snapshot = await phoneCall("GET", "/api/bots?messages=200&tail=20");
    assert.equal(snapshot.status, 200);
    const sent = await phoneCall("POST", `/api/bots/${bot}/messages`, {
      threadId: thread, text: "Stop this phone fixture.", sendId: randomUUID(),
    });
    assert.equal(sent.status, 202, JSON.stringify(sent.body));
    const { event: started } = await stream.until((frame) => frame.kind === "runtime" && frame.event.type === "turn.started" && frame.event.threadId === thread);
    await stream.until((frame) => frame.kind === "runtime" && frame.event.type === "content.delta" && frame.event.threadId === thread);
    const stopped = await phoneCall("POST", `/api/bots/${bot}/interrupt`, { threadId: thread, turnId: started.turnId });
    assert.deepEqual(stopped, { status: 200, body: { ok: true } });
    const frames = await replay(session, token, snapshot.body.cursor,
      (frame) => frame.kind === "message" && frame.threadId === thread && frame.message.tool?.name?.startsWith("stopped:"));
    const live = frames.at(-1);
    assert.equal(live.message.tool.name, "stopped: You stopped this.");
    await stream.until((frame) => frame.kind === "runtime" && frame.event.type === "turn.completed" && frame.event.turnId === started.turnId);
    const history = await phoneCall("GET", `/api/threads/${thread}/messages?limit=50`);
    assert.equal(history.status, 200);
    const note = history.body.messages.find((row) => row.id === live.message.id);
    assert.ok(note, "the live Stop note survives a phone refresh");
    assert.equal(note.turnId, started.turnId);
    const user = history.body.messages.find((row) => row.id === sent.body.message.id);
    assert.equal(user.requestCancelled, true);
    const desktop = stream.frames.find((frame) => frame.kind === "message" && frame.message.id === note.id);
    assert.ok(desktop, "phone and desktop receive the same Stop row");
    assert.deepEqual(live.message, desktop.message);
    assert.deepEqual(live.message, note);
    results.push({ live: shape(live.message), history: shape(note), cancelled: user.requestCancelled });
  }
  assert.deepEqual(results[1], results[0]);
});

test("a phone follows send, first text, Stop and the saved turn alike on every Companion", {
  skip: process.platform === "win32", timeout: 180_000,
}, async (t) => {
  const { openEvents } = await import("../../../../verification/fixtures/mobile-direct.mjs");
  const results = {};
  for (const [topology, side, companion] of [["T1", "node", "node"], ["T2", "rust", "node"], ["T3", "rust", "rust"]]) {
    const companionToken = randomBytes(32).toString("base64url");
    const { api, bot, thread, shape } = await claudeAskRig(t, side, { companionToken });
    const { session, token, callPhone } = await connectFixturePhone(t, companion, api, companionToken);
    const snapshot = await callPhone("GET", "/api/bots?messages=200&tail=20");
    assert.equal(snapshot.status, 200);
    const { req, response } = await openEvents(session, token, snapshot.body.cursor);
    t.after(() => req.destroy());
    const origin = performance.now();
    const elapsed = () => Math.round(performance.now() - origin);
    const seen = [];
    response.setEncoding("utf8");
    let pending = "";
    response.on("data", (chunk) => {
      const events = (pending + chunk).split("\n\n");
      pending = events.pop();
      for (const event of events) {
        const data = event.split("\n").find((line) => line.startsWith("data: "));
        if (data) seen.push({ ms: elapsed(), frame: JSON.parse(data.slice(6)) });
      }
    });
    const next = (matches) => waitFor(async () => seen.find(({ frame }) => matches(frame)), 4_000);
    const runtime = (type) => ({ kind, event }) => kind === "runtime" && event.threadId === thread && event.type === type;

    const sent = await callPhone("POST", `/api/bots/${bot}/messages`, { threadId: thread, text: "Stream to this phone.", sendId: randomUUID() });
    assert.equal(sent.status, 202, JSON.stringify(sent.body));
    const accepted = elapsed();
    const started = await next(runtime("turn.started"));
    const first = await next(runtime("content.delta"));
    const live = await callPhone("GET", `/api/threads/${thread}/messages?limit=50`);
    const stopped = await callPhone("POST", `/api/bots/${bot}/interrupt`, { threadId: thread, turnId: started.frame.event.turnId });
    assert.deepEqual(stopped, { status: 200, body: { ok: true } });
    const stopAnswered = elapsed();
    const ended = await next(runtime("turn.completed"));
    const saved = await waitFor(async () => {
      const history = await callPhone("GET", `/api/threads/${thread}/messages?limit=50`);
      return history.body.messages.some((row) => row.kind === "digest") && history.body.messages;
    }, 4_000);
    t.diagnostic(JSON.stringify({ topology, accepted, started: started.ms, firstText: first.ms, stopAnswered, ended: ended.ms, saved: elapsed() }));
    t.diagnostic(JSON.stringify({ topology, frames: seen.map(({ frame }) => frame.event?.type ?? frame.kind) }));
    const request = live.body.messages.find((row) => row.id === sent.body.message.id);
    results[topology] = {
      firstText: first.frame.event.delta,
      pendingWhileLive: request.requestPending,
      stopReason: ended.frame.event.stopReason,
      saved: saved.slice(saved.findIndex((row) => row.id === request.id)).map((row) => {
        const { digest, sendId: _send, itemId: _item, turnCompletedAt: _completed, ...rest } = shape(row);
        return { ...rest, ...(digest ? { digest: { tools: digest.tools, reply: digest.reply, error: digest.error } } : {}) };
      }),
    };
  }
  assert.equal(results.T1.pendingWhileLive, true);
  assert.ok(results.T1.firstText);
  assert.deepEqual(results.T2, results.T1);
  assert.deepEqual(results.T3, results.T1);
});

test("a phone behind Node's Companion queues, cancels and answers a card on Rust like on pinned Node", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const results = [];
  for (const side of ["node", "rust"]) {
    const companionToken = randomBytes(32).toString("base64url");
    const { api, bot, thread, finish, turnLaunch, askSocket, cardFrame } = await claudeAskRig(t, side, { companionToken });
    const { callPhone } = await connectFixturePhone(t, "node", api, companionToken);
    const send = (text, extra) => callPhone("POST", `/api/bots/${bot}/messages`, { threadId: thread, text, sendId: randomUUID(), ...extra });
    assert.equal((await send("Ask before reading.")).status, 202);
    const engine = await askSocket((await turnLaunch(new Set())).pid);
    const queued = await send("Then summarize it.", { followUp: "queue" });
    const cancelled = await callPhone("DELETE", `/api/bots/${bot}/queue/${queued.body.queueId}`, { threadId: thread });
    engine.ask("phone-card", "WebFetch", { url: "https://example.invalid" });
    await cardFrame("phone-card");
    const answered = await callPhone("POST", `/api/bots/${bot}/respond`, { threadId: thread, requestId: "phone-card", behavior: "allow" });
    const verdict = await engine.answer("phone-card");
    const forged = [];
    for (const [method, path, body] of [
      ["POST", "messages", { threadId: thread, text: "Forged.", sendId: randomUUID() }],
      ["POST", "interrupt", { threadId: thread }],
      ["POST", "respond", { threadId: thread, requestId: "phone-card", behavior: "allow" }],
      ["DELETE", `queue/${queued.body.queueId}`, { threadId: thread }],
    ]) {
      const response = await fetch(`${api.url}/api/bots/${bot}/${path}`, {
        method, body: JSON.stringify(body), headers: {
          "content-type": "application/json", "x-openmausbot-companion": "1",
          "x-openmausbot-companion-device": "fixture", "x-openmausbot-companion-auth": randomBytes(32).toString("base64url"),
        },
      });
      forged.push(response.status);
      await response.arrayBuffer();
    }
    await writeFile(finish, "finish");
    results.push({ queued: queued.status, cancelled, answered, behavior: verdict.behavior, forged });
  }
  assert.equal(results[0].queued, 202);
  assert.equal(results[0].cancelled.status, 200);
  assert.equal(results[0].answered.status, 200);
  assert.equal(results[0].behavior, "allow");
  assert.deepEqual(results[0].forged, [403, 403, 403, 403]);
  assert.deepEqual(results[1], results[0]);
});

test("two cards open at once are answered apart and out of order like pinned Node", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const results = [];
  for (const side of ["node", "rust"]) {
    const { api, bot, thread, finish, turnLaunch, askSocket, cardFrame } = await claudeAskRig(t, side);
    assert.equal((await call(api, "POST", `/api/bots/${bot}/messages`, { threadId: thread, text: "Ask twice.", sendId: randomUUID() })).status, 202);
    const engine = await askSocket((await turnLaunch(new Set())).pid);
    for (const id of ["card-one", "card-two"]) {
      engine.ask(id, "WebFetch", { url: `https://${id}.invalid` });
      await cardFrame(id);
    }
    const outcomes = [];
    for (const [requestId, behavior] of [["card-one", "deny"], ["card-two", "allow"], ["card-one", "allow"]]) {
      outcomes.push(await call(api, "POST", `/api/bots/${bot}/respond`, { threadId: thread, requestId, behavior }));
    }
    const behaviors = [(await engine.answer("card-one")).behavior, (await engine.answer("card-two")).behavior];
    await writeFile(finish, "finish");
    results.push({ outcomes: outcomes.map(({ status, body }) => ({ status, body })), behaviors });
  }
  assert.deepEqual(results[0].behaviors, ["deny", "allow"]);
  assert.deepEqual(results[1], results[0]);
});

for (const [name, tool, input] of [
  ["permission card", "WebFetch", { url: "https://withdrawn.invalid" }],
  ["question card", "AskUserQuestion", { questions: [{ question: "Which one?", options: ["a", "b"] }] }],
]) test(`a ${name} the engine withdraws closes and the turn goes on like pinned Node`, {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const results = [];
  for (const side of ["node", "rust"]) {
    const { root, api, bot, thread, stream, finish, turnLaunch, askSocket, cardFrame, taskActivity, shape, runtimeShape } = await claudeAskRig(t, side, {
      prepare: async ({ dir }) => {
        const cli = join(dir, "..", "claude");
        await rename(cli, `${cli}-engine`);
        const quoted = [process.execPath, fileURLToPath(new URL("../fixtures/withdraw-relay.mjs", import.meta.url)), `${cli}-engine`, join(dir, "..")]
          .map((value) => `'${value}'`).join(" ");
        await writeFile(cli, `#!/bin/sh\nexec ${quoted} "$@"\n`, { mode: 0o700 });
      },
    });
    assert.equal((await call(api, "POST", `/api/bots/${bot}/messages`, { threadId: thread, text: "Ask and withdraw.", sendId: randomUUID() })).status, 202);
    const engine = await askSocket((await turnLaunch(new Set())).pid);
    engine.ask("withdrawn", tool, input);
    await cardFrame("withdrawn");
    const waiting = await taskActivity();
    await writeFile(join(root, "withdrawn"), "");
    const { event } = await stream.until((frame) => frame.kind === "runtime" && frame.event.type === "request.resolved" && frame.event.requestId === "withdrawn");
    const working = await waitFor(async () => {
      const now = await taskActivity();
      return now.task === "working" && now;
    }, 5_000);
    const late = tool === "WebFetch"
      ? await call(api, "POST", `/api/bots/${bot}/respond`, { threadId: thread, requestId: "withdrawn", behavior: "allow" })
      : undefined;
    engine.ask("next", "WebFetch", { url: "https://next.invalid" });
    await cardFrame("next");
    const next = await call(api, "POST", `/api/bots/${bot}/respond`, { threadId: thread, requestId: "next", behavior: "allow" });
    assert.equal((await engine.answer("next")).behavior, "allow");
    await stream.until((frame) => frame.kind === "message.patch" && frame.message.card?.requestId === "next" && frame.message.card.answeredBy);
    await writeFile(finish, "finish");
    await stream.until((frame) => frame.kind === "runtime" && frame.event.type === "turn.completed");
    const settled = await waitFor(async () => {
      const now = await taskActivity();
      return now.task !== "working" && now;
    }, 5_000);
    const page = await call(api, "GET", `/api/threads/${thread}/messages?limit=30`);
    results.push({
      waiting, event: runtimeShape(event), working, late, next, settled,
      cards: page.body.messages.filter(({ card }) => card).map(shape),
    });
  }
  assert.deepEqual(results[1], results[0]);
});

test("an encrypted Companion edit retries its own thread like pinned Node", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const comparison = [];
  const sendId = randomUUID();
  for (const side of ["node", "rust"]) {
    const companionToken = randomBytes(32).toString("base64url");
    const { api, bot, thread, firstTask, stream, finish, launches, shape } =
      await claudeAskRig(t, side, { companionToken, seedMode: "seed-history", candidateBinary: binary });
    const { callPhone } = await connectFixturePhone(t, side, api, companionToken);
    const history = async (id) => {
      const response = await callPhone("GET", `/api/threads/${id}/messages?limit=10`);
      assert.equal(response.status, 200, JSON.stringify(response.body));
      return response.body;
    };
    const before = await history(thread);
    const origin = await history(firstTask);
    const source = origin.messages.findLast((row) => row.role === "user");
    assert.equal(source?.role, "user");
    const path = `/api/bots/${bot}/messages/${source.id}/edit`;
    const text = "Edit the other conversation from the phone.";
    const attempt = { threadId: firstTask, text, sendId };

    const ambiguous = await callPhone("POST", path, { text, sendId: attempt.sendId });
    assert.equal(ambiguous.status, 409, JSON.stringify(ambiguous.body));
    assert.match(ambiguous.body.error, /Update the OpenMausBot app on this device.*choose a thread/);
    assert.deepEqual(await history(firstTask), origin);
    assert.deepEqual(await history(thread), before);

    const accepted = await callPhone("POST", path, attempt);
    assert.equal(accepted.status, 202, JSON.stringify(accepted.body));
    const row = accepted.body.message;
    assert.equal(row.text, text);
    assert.equal(row.parentId, source.parentId);
    const { event: started } = await stream.until((frame) => frame.kind === "runtime" && frame.event.type === "turn.started" && frame.event.threadId === firstTask);
    const retry = await callPhone("POST", path, attempt);
    assert.deepEqual(retry, { status: 202, body: { ok: true, message: { ...row, requestPending: true } } });
    const conflict = await callPhone("POST", path, { ...attempt, text: "Conflicting edit" });
    assert.equal(conflict.status, 409, JSON.stringify(conflict.body));

    await writeFile(finish, "ok");
    await stream.until((frame) => frame.kind === "runtime" && frame.event.type === "turn.completed" && frame.event.turnId === started.turnId);
    const edited = await history(firstTask);
    assert.equal(edited.messages.filter((message) => message.id === row.id).length, 1);
    assert.deepEqual(await history(thread), before);
    const snapshot = await callPhone("GET", SNAPSHOT);
    assert.equal(snapshot.status, 200);
    assert.equal(snapshot.body.bots.find(({ id }) => id === bot).threadId, thread);
    const log = (await readFile(launches, "utf8")).trim().split("\n").map(JSON.parse);
    assert.equal(log.filter(({ argv }) => argv.includes("stream-json") && !argv.includes("--no-session-persistence")).length, 1);
    comparison.push({ ambiguous, conflict, message: shape(row) });
  }
  assert.deepEqual(comparison[1], comparison[0]);
});

for (const format of [2, 3]) {
  test(`encrypted Companion task metadata preserves the selected thread on format ${format} like pinned Node`, {
    skip: process.platform === "win32", timeout: 120_000,
  }, async (t) => {
    const comparison = [];
    const title = "Pinned from the phone";
    for (const side of ["node", "rust"]) {
      const companionToken = randomBytes(32).toString("base64url");
      const { api, bot, thread, firstTask } = await claudeAskRig(t, side, {
        companionToken, dispatch: false, candidateBinary: binary,
        seedMode: format === 2 ? "seed-history-inline" : "seed-http",
        prepare: async ({ dir }) => {
          assert.equal(JSON.parse(await readFile(join(dir, "data-format.json"), "utf8")).format, format);
        },
      });
      const { callPhone } = await connectFixturePhone(t, side, api, companionToken);
      const initial = await callPhone("GET", SNAPSHOT);
      assert.equal(initial.status, 200);
      const before = initial.body.bots.find(({ id }) => id === bot);
      assert.equal(before.threadId, thread);
      const previous = before.tasks.find(({ threadId }) => threadId === firstTask);
      assert.equal(previous.title, "First Node task");
      const message = before.messages.find((row) => row.role === "user");
      assert.ok(message);
      const path = `/api/bots/${bot}/tasks/${firstTask}`;

      const rejected = await callPhone("PATCH", path, { title: "Must stay unsaved", pinnedMessageId: message.id });
      assert.deepEqual(rejected, {
        status: 400, body: { error: "pinnedMessageId must belong to this thread" },
      });
      const unchanged = await callPhone("GET", SNAPSHOT);
      assert.equal(unchanged.status, 200);
      assert.deepEqual(unchanged.body.bots.find(({ id }) => id === bot), before);

      const saved = await callPhone("PATCH", path, { title, pinned: true });
      assert.equal(saved.status, 200, JSON.stringify(saved.body));
      assert.equal(saved.body.bot.threadId, thread);
      assert.equal(saved.body.task.threadId, firstTask);
      assert.equal(saved.body.task.title, title);
      assert.equal(saved.body.task.pinned, true);
      assert.doesNotMatch(JSON.stringify(saved.body), /resumeCursors|fixture-private-provider-cursor/);
      const reopened = await callPhone("GET", SNAPSHOT);
      assert.equal(reopened.status, 200);
      const after = reopened.body.bots.find(({ id }) => id === bot);
      assert.equal(after.threadId, thread);
      assert.deepEqual(after.messages, before.messages);
      const { title: storedTitle, pinned } = after.tasks.find(({ threadId }) => threadId === firstTask);
      comparison.push({ rejected, storedTitle, pinned });
    }
    assert.deepEqual(comparison[1], comparison[0]);
  });
}

for (const format of [2, 3]) {
  test(`encrypted Companion read marks preserve the held and selected threads on format ${format} like pinned Node`, {
    skip: process.platform === "win32", timeout: 90_000,
  }, async (t) => {
    const { root, children } = await fixture(t, "omb-companion-read-");
    const nodeDir = join(root, "node");
    const rustDir = join(root, "rust");
    await mkdir(nodeDir);
    const { bot, active, conversation: { held, heldReply, unread, unreadReply } } = await seed(nodeDir, format === 2 ? "seed-conversation-writes-inline" : undefined);
    assert.equal(JSON.parse(await readFile(join(nodeDir, "data-format.json"), "utf8")).format, format);
    await copyWorkspace(nodeDir, rustDir);
    const companionDir = join(root, "companion");
    await run(process.execPath, [upstreamPath("backend/rust/tests/fixtures/companion-direct.mjs"), "seed-local"], {
      env: { HOME: root, OMB_COMPANION_DIR: companionDir }, timeout: 10_000,
    });
    const owner = randomBytes(32).toString("base64url");
    const companionToken = randomBytes(32).toString("base64url");
    const answers = [];
    for (const [side, directory] of [["node", nodeDir], ["rust", rustDir]]) {
      const server = side === "node"
        ? await startNode(children, directory, owner, companionToken)
        : await startRust(children, directory, owner, {
          HOME: root, PATH: process.env.PATH, OMB_COMPANION_DIR: companionDir, OMB_CLAUDE_DISPATCH: "0",
        }, binary, companionToken);
      const { callPhone } = await connectFixturePhone(t, side, { ...server, owner }, companionToken);
      const stored = (threadId) => {
        if (format === 2) {
          const roster = JSON.parse(readFileSync(join(directory, "bots.json"), "utf8"));
          return roster.find(({ id }) => id === bot).tasks.find((task) => task.threadId === threadId);
        }
        const db = new DatabaseSync(join(directory, "registry.db"), { readOnly: true });
        try {
          const row = db.prepare("SELECT record FROM threads WHERE owner_kind = 'bot' AND owner_id = ? AND thread_id = ?").get(bot, threadId);
          return JSON.parse(row.record);
        } finally {
          db.close();
        }
      };
      const path = `/api/bots/${bot}/read`;
      const before = withoutCursor(await callPhone("GET", SNAPSHOT));
      assert.equal(before.status, 200);
      const selected = stored(active);
      const heldBefore = stored(held);
      const unreadBefore = stored(unread);
      assert.equal(heldBefore.unread, true);
      assert.equal(heldBefore.heldUnread, heldReply);
      assert.equal(unreadBefore.unread, true);
      const ambiguous = await callPhone("POST", path, {});
      assert.equal(ambiguous.status, 409, JSON.stringify(ambiguous.body));
      assert.match(ambiguous.body.error, /Update the OpenMausBot app on this device.*choose a thread/);
      const seen = await callPhone("POST", path, { threadId: held, reason: "seen" });
      assert.equal(seen.status, 200, JSON.stringify(seen.body));
      assert.equal(seen.body.bot.tasks.find(({ threadId }) => threadId === held).unread, true);
      assert.deepEqual(withoutCursor(await callPhone("GET", SNAPSHOT)), before);
      assert.deepEqual(stored(unread), unreadBefore);
      assert.deepEqual(stored(held), heldBefore);
      assert.deepEqual(stored(active), selected);

      const marked = await callPhone("POST", path, { threadId: unread, reason: "seen" });
      assert.equal(marked.status, 200, JSON.stringify(marked.body));
      assert.equal(marked.body.bot.threadId, active);
      assert.equal(marked.body.bot.tasks.find(({ threadId }) => threadId === unread).unread, false);
      assert.doesNotMatch(JSON.stringify(marked.body), /resumeCursors|fixture-private-provider-cursor/);
      await waitFor(() => stored(unread).lastReadMessageId === unreadReply, 3_000);
      const saved = stored(unread);
      assert.deepEqual(saved, { ...unreadBefore, unread: false, lastReadMessageId: unreadReply });
      assert.deepEqual(stored(held), heldBefore);
      assert.deepEqual(stored(active), selected);
      const after = withoutCursor(await callPhone("GET", SNAPSHOT));
      assert.equal(after.status, 200);
      assert.deepEqual(after.body.bots.find(({ id }) => id === bot).messages, before.body.bots.find(({ id }) => id === bot).messages);
      answers.push({ ambiguous, seen, marked, after, saved });
    }
    assert.deepEqual(answers[1], answers[0]);
  });
}

test("Claude starts with Node-captured memory and matches its memory prompt", {
  skip: process.platform === "win32", timeout: 180_000,
}, async (t) => {
  const results = [];
  for (const side of ["node", "rust"]) {
    const rig = await claudeAskRig(t, side, {
      prepare: async ({ children, dir, owner, bot, thread }) => {
        const workspace = join(dir, "workspaces", bot);
        await mkdir(join(workspace, "memory"), { recursive: true });
        await writeFile(join(workspace, "MEMORY.md"), "# Memory\nThe owner likes figs.\n- 2000-01-01 · from owner · Expired fixture note. · until 2000-01-02\n  Expired continuation.\n  ```\n  expired fenced text\n  ```\n- 2000-01-01 · ~~Struck fixture note. · until 2000-01-02~~\n");
        await writeFile(join(workspace, "memory", "trip.md"), "---\ntitle: Travel\ndescription: Upcoming trips\naliases: [holiday, vacation]\n---\nPrivate topic body.\n");
        const topicCases = JSON.parse(await readFile(new URL("../../../../verification/baselines/2026-12-19-memory-headers/headers.json", import.meta.url), "utf8")).cases;
        for (const topic of topicCases) {
          await writeFile(join(workspace, "memory", `header-${topic.name}.md`), topic.text);
        }
        const server = await startNode(children, dir, owner);
        const stream = await openSse(server.url + "/api/events?frames=thread", { [ownerHeader]: owner, "sec-fetch-site": "same-origin" });
        try {
          await stream.until((frame) => frame.kind === "hello");
          await writeFile(join(dirname(dir), "finish"), "ok");
          const sent = await call({ ...server, owner }, "POST", `/api/bots/${bot}/messages`, { threadId: thread, text: "Capture fixture memory.", sendId: randomUUID() });
          assert.equal(sent.status, 202);
          await stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === thread && frame.event.type === "turn.completed", 20_000);
        } finally {
          stream.close();
          await waitForExit(server.child, { signal: "SIGTERM", graceMs: 10_000 });
        }
        assert.ok((await readdir(join(workspace, "memory"))).length > 1, "Node captured memory beside the seeded topic");
        await rm(join(dirname(dir), "dump.json"));
      },
    });
    const { api, bot, thread, stream, root, turnLaunch } = rig;
    const sent = await call(api, "POST", `/api/bots/${bot}/messages`, { threadId: thread, text: "Recall my notes.", sendId: randomUUID() });
    assert.equal(sent.status, 202, JSON.stringify(sent.body));
    await stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === thread && frame.event.type === "turn.completed", 20_000);
    await turnLaunch(new Set());
    const dump = JSON.parse(await readFile(join(root, "dump.json"), "utf8"));
    const prompt = dump.systemPrompt.replaceAll(`/private${root}`, root).replaceAll(root, "<root>").replaceAll(bot, "<bot>");
    const memory = prompt.slice(prompt.indexOf("\n\nYour memory (MEMORY.md):"));
    assert.ok(memory.startsWith("\n\nYour memory (MEMORY.md):\n# Memory\nThe owner likes figs.\n"));
    assert.ok(memory.includes("- memory/trip.md — Travel — Upcoming trips (also: holiday, vacation)"));
    assert.ok(!memory.includes("Private topic body."));
    assert.ok(!memory.includes("Expired fixture note."));
    assert.ok(!memory.includes("Expired continuation."));
    assert.ok(memory.includes("Struck fixture note."));
    results.push(memory);
  }
  assert.equal(results[1], results[0]);
});

async function claudeApprovalTrace(t, side) {
  const {
    bot, thread, api, stream, finish, turnLaunch, askSocket, cardFrame, patchFrame, taskActivity, shape, runtimeShape,
  } = await claudeAskRig(t, side);
  const trace = {};

  const launched = new Set();
  const sent = await call(api, "POST", `/api/bots/${bot}/messages`, { threadId: thread, text: "Run the two fixture tools.", sendId: randomUUID() });
  assert.equal(sent.status, 202, JSON.stringify(sent.body));
  const { event: started } = await stream.until((frame) => frame.kind === "runtime" && frame.event.type === "turn.started" && frame.event.threadId === thread);
  const first = await turnLaunch(launched);
  launched.add(first.pid);
  const engine = await askSocket(first.pid);

  const asks = [
    { id: "toolu_fixture_allow", tool: "Bash", input: { command: "echo fixture approval", description: "Print a line" }, behavior: "allow", always: true },
    { id: "toolu_fixture_deny", tool: "WebFetch", input: { url: "https://example.invalid/notes", prompt: "Read it" }, behavior: "deny" },
  ];
  trace.asks = [];
  for (const ask of asks) {
    engine.ask(ask.id, ask.tool, ask.input);
    const { message: card } = await cardFrame(ask.id);
    const { event: opened } = await stream.until((frame) => frame.kind === "runtime" && frame.event.type === "request.opened"
      && frame.event.requestId === ask.id);
    assert.equal(opened.turnId, started.turnId);
    const waiting = await taskActivity();
    const patched = patchFrame(card.id);
    const unauthorized = await call(api, "POST", `/api/bots/${bot}/respond`, {
      threadId: thread, requestId: ask.id, behavior: "allow",
    }, { "content-type": "application/json" });
    const responded = await call(api, "POST", `/api/bots/${bot}/respond`, {
      threadId: thread, requestId: ask.id, behavior: ask.behavior, ...(ask.always ? { always: true } : {}),
    });
    const answer = await engine.answer(ask.id);
    const { message: settled } = await patched;
    const { event: resolved } = await stream.until((frame) => frame.kind === "runtime" && frame.event.type === "request.resolved"
      && frame.event.requestId === ask.id);
    trace.asks.push({
      card: shape(card), opened: runtimeShape(opened), waiting, unauthorized: unauthorized.status, responded, answer,
      settled: shape(settled), resolved: runtimeShape(resolved), after: await taskActivity(),
    });
  }
  await writeFile(finish, "finish");
  const { event: completed } = await stream.until((frame) => frame.kind === "runtime" && frame.event.type === "turn.completed"
    && frame.event.turnId === started.turnId);
  trace.completed = completed.ok;
  await rm(finish);

  const stopping = await call(api, "POST", `/api/bots/${bot}/messages`, { threadId: thread, text: "Ask once more, then stop.", sendId: randomUUID() });
  assert.equal(stopping.status, 202, JSON.stringify(stopping.body));
  const { event: second } = await stream.until((frame) => frame.kind === "runtime" && frame.event.type === "turn.started"
    && frame.event.threadId === thread && frame.event.turnId !== started.turnId);
  const relaunch = await turnLaunch(launched, 3_000).catch(() => null);
  const stopEngine = relaunch ? await askSocket(relaunch.pid) : engine;
  stopEngine.ask("toolu_fixture_stop", "Write", { file_path: "notes.txt", content: "draft" });
  const { message: stopCard } = await cardFrame("toolu_fixture_stop");
  const stopPatch = patchFrame(stopCard.id);
  const stopped = await call(api, "POST", `/api/bots/${bot}/interrupt`, { threadId: thread, turnId: second.turnId });
  trace.stop = {
    card: shape(stopCard), stopped, settled: shape((await stopPatch).message),
    completed: runtimeShape((await stream.until((frame) => frame.kind === "runtime" && frame.event.type === "turn.completed"
      && frame.event.turnId === second.turnId)).event),
    late: await call(api, "POST", `/api/bots/${bot}/respond`, { threadId: thread, requestId: "toolu_fixture_stop", behavior: "allow" }),
  };
  await waitFor(async () => {
    const activity = await call(api, "GET", "/api/admin-activity?what=approvals");
    trace.decisions = activity.body.entries?.map(({ requestId, threadId, who, what, tool, summary }) => {
      assert.equal(threadId, thread);
      return { requestId, who, what, tool, summary };
    });
    return trace.decisions?.length >= 2;
  }, 5_000).catch(() => {});
  return trace;
}

test("Claude streams a space-free CJK delta before the turn ends", {
  skip: process.platform === "win32", timeout: 60_000,
}, async (t) => {
  const head = "流式回复应当立即显示";
  const reply = `${head}而不是等到整段结束`;
  const trace = async (side) => {
    const { root, children, streams } = await fixture(t, `omb-claude-cjk-${side}-`);
    const dir = join(root, "workspace");
    await mkdir(dir);
    const { bot, active: thread } = await seedWorkspace(dir, "seed-http");
    const owner = randomBytes(32).toString("base64url");
    const cli = join(root, "claude");
    const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
    const executable = [process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(quote).join(" ");
    await writeFile(cli, [
      "#!/bin/sh",
      `export FAKE_CLAUDE_STREAM_CADENCE=${head.length}:4000 FAKE_CLAUDE_TOOL_CALLS='[]'`,
      `export FAKE_CLAUDE_REPLIES=${quote(JSON.stringify([reply]))}`,
      `exec ${executable} "$@"`,
      "",
    ].join("\n"), { mode: 0o700 });
    await writeFile(join(dir, "config.json"), JSON.stringify({
      instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } },
    }));
    await mkdir(join(dir, "tmp"), { recursive: true });
    const server = side === "node"
      ? await startNode(children, dir, owner)
      : await startRust(children, dir, owner, { OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: process.env.PATH }, dispatchBinary);
    const stream = await openSse(server.url + "/api/events?frames=thread", { [ownerHeader]: owner, "sec-fetch-site": "same-origin" });
    streams.push(stream);
    await stream.until((frame) => frame.kind === "hello");
    const sent = await call({ ...server, owner }, "POST", `/api/bots/${bot}/messages`, { threadId: thread, text: "用中文回答。", sendId: randomUUID() });
    assert.equal(sent.status, 202, JSON.stringify(sent.body));
    const of = (type) => stream.frames.filter((frame) => frame.kind === "runtime" && frame.event.threadId === thread && frame.event.type === type);
    await stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === thread && frame.event.type === "content.delta");
    const early = { first: of("content.delta").map(({ event }) => event.delta), committed: of("item.completed").length, ended: of("turn.completed").length };
    await stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === thread && frame.event.type === "turn.completed");
    return { early, deltas: of("content.delta").map(({ event }) => event.delta) };
  };
  const [node, rust] = await Promise.all([trace("node"), trace("rust")]);
  assert.deepEqual(rust.early, { first: [head], committed: 0, ended: 0 });
  assert.deepEqual(rust, node);
});

const bigBytes = process.env.OMB_BIG_BYTES ?? 12_582_912;

const bigToolCalls = (command) => `export FAKE_CLAUDE_RUN_BASH=1 FAKE_CLAUDE_TOOL_CALLS='${JSON.stringify([{ name: "Bash", input: { command } }])}'`;

async function timedBinary(root, real, log) {
  const wrapper = join(root, "timed-backend");
  await writeFile(wrapper, [
    "#!/bin/sh",
    `/usr/bin/time -l -o '${log}' '${real}' "$@" <&0 &`,
    "timer=$!",
    "trap 'kill -TERM $(pgrep -P $timer) 2>/dev/null' TERM INT",
    'while kill -0 $timer 2>/dev/null; do wait $timer; done',
    "",
  ].join("\n"), { mode: 0o700 });
  return wrapper;
}

async function claudeReplyTrace(t, side, { reply, chunk, startDelay = 0, bash, rssLog, realBinary = dispatchBinary, light = false }) {
  const { root, children, streams } = await fixture(t, `omb-claude-reply-${side}-`);
  const dir = join(root, "workspace");
  await mkdir(dir);
  const { bot, active: thread } = await seedWorkspace(dir, "seed-http");
  const owner = randomBytes(32).toString("base64url");
  const cli = join(root, "claude");
  const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
  const executable = [process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(quote).join(" ");
  if (light) {
    await writeFile(cli, [
      "#!/bin/sh",
      'case "$*" in *stream-json*) ;; *) echo "2.1.332 (Claude Code)"; exit 0;; esac',
      'while [ $# -gt 0 ]; do case "$1" in --session-id|--resume) sid="$2";; esac; shift; done',
      "IFS= read -r input",
      `printf '%s\\n' '{"type":"system","subtype":"init","session_id":"'"$sid"'","model":"fake","permissionMode":"default","tools":[]}'`,
      `printf '%s\\n' '{"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","id":"tu1","name":"Bash","input":{"command":"x"}}]}}'`,
      `printf '%s' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tu1","is_error":false,"content":"'`,
      `head -c ${bigBytes} /dev/zero | tr '\\0' x`,
      `printf '%s\\n' '"}]}}'`,
      `printf '%s\\n' '{"type":"assistant","message":{"id":"m2","content":[{"type":"text","text":"${reply}"}]}}'`,
      `printf '%s\\n' '{"type":"result","subtype":"success","is_error":false,"result":"${reply}","session_id":"'"$sid"'","total_cost_usd":0.01,"usage":{"input_tokens":1,"output_tokens":1}}'`,
      "cat >/dev/null",
      "",
    ].join("\n"), { mode: 0o700 });
  } else await writeFile(cli, [
    "#!/bin/sh",
    `case "$*" in *stream-json*) sleep ${startDelay};; esac`,
    bash ? bigToolCalls(bash) : "export FAKE_CLAUDE_TOOL_CALLS='[]'",
    `export FAKE_CLAUDE_STREAM_CADENCE=${chunk}:1`,
    `export FAKE_CLAUDE_REPLIES=${quote(JSON.stringify([reply]))}`,
    `exec ${executable} "$@"`,
    "",
  ].join("\n"), { mode: 0o700 });
  await writeFile(join(dir, "config.json"), JSON.stringify({
    instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } },
  }));
  await mkdir(join(dir, "tmp"), { recursive: true });
  const server = side === "node"
    ? await startNode(children, dir, owner)
    : await startRust(children, dir, owner, { OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: process.env.PATH }, rssLog ? await timedBinary(root, realBinary, rssLog) : dispatchBinary);
  const stream = await openSse(server.url + "/api/events?frames=thread", { [ownerHeader]: owner, "sec-fetch-site": "same-origin" });
  streams.push(stream);
  await stream.until((frame) => frame.kind === "hello");
  const sent = await call({ ...server, owner }, "POST", `/api/bots/${bot}/messages`, { threadId: thread, text: "Write at length.", sendId: randomUUID() });
  assert.equal(sent.status, 202, JSON.stringify(sent.body));
  const { event } = await stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === thread
    && frame.event.type === "turn.completed", startDelay * 1_000 + 20_000);
  const page = await call({ ...server, owner }, "GET", `/api/threads/${thread}/messages?limit=20`);
  const result = { ok: event.ok, reply: page.body.messages.findLast((row) => row.role === "bot" && row.kind === "text")?.text };
  if (rssLog) await waitForExit(server.child, { signal: "SIGTERM", graceMs: 10_000 });
  return result;
}

test("Claude completes a turn whose tool result is 12 MiB like pinned Node", { skip: process.platform === "win32", timeout: 120_000 }, async (t) => {
  const options = { reply: "Done.", chunk: 64, bash: `head -c ${bigBytes} /dev/zero | tr '\\0' x` };
  const [node, rust] = await Promise.all(["node", "rust"].map((side) => claudeReplyTrace(t, side, options)));
  assert.deepEqual(node, { ok: true, reply: options.reply });
  assert.deepEqual(rust, node);
});

test("Claude backend peak RSS on a 12 MiB tool result is logged", { skip: !process.env.OMB_RSS_LOG || process.platform === "win32", timeout: 120_000 }, async (t) => {
  const rust = await claudeReplyTrace(t, "rust", {
    reply: "Done.", chunk: 64, light: true,
    rssLog: process.env.OMB_RSS_LOG, realBinary: process.env.OMB_RSS_BIN ?? dispatchBinary,
  });
  assert.deepEqual(rust, { ok: true, reply: "Done." });
});

for (const [name, options] of [
  ["a long streamed reply", { reply: "A sentence of an ordinary long answer. ".repeat(1_000), chunk: 16 }],
  ["a reply that starts after 33 seconds", { reply: "Slow to start.", chunk: 64, startDelay: 33 }],
]) {
  test(`Claude completes ${name} like pinned Node`, { skip: process.platform === "win32", timeout: 90_000 }, async (t) => {
    const [node, rust] = await Promise.all(["node", "rust"].map((side) => claudeReplyTrace(t, side, options)));
    assert.deepEqual(node, { ok: true, reply: options.reply });
    assert.deepEqual(rust, node);
  });
}

test("Claude plain send persists the transcript rows pinned Node writes", {
  skip: process.platform === "win32", timeout: 90_000,
}, async (t) => {
  const reply = "Persisted reply, written to the transcript.";
  const trace = async (side) => {
    const { root, children, streams } = await fixture(t, `omb-claude-persist-${side}-`);
    const dir = join(root, "workspace");
    await mkdir(dir);
    const { bot, active: thread } = await seedWorkspace(dir, "seed-http");
    const owner = randomBytes(32).toString("base64url");
    const cli = join(root, "claude");
    const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
    const executable = [process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(quote).join(" ");
    await writeFile(cli, [
      "#!/bin/sh",
      `export FAKE_CLAUDE_STREAM_CADENCE=8:1 FAKE_CLAUDE_TOOL_CALLS='[]'`,
      `export FAKE_CLAUDE_REPLIES=${quote(JSON.stringify([reply]))}`,
      `exec ${executable} "$@"`,
      "",
    ].join("\n"), { mode: 0o700 });
    await writeFile(join(dir, "config.json"), JSON.stringify({
      instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } },
    }));
    await mkdir(join(dir, "tmp"), { recursive: true });
    const server = side === "node"
      ? await startNode(children, dir, owner)
      : await startRust(children, dir, owner, { OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: process.env.PATH }, dispatchBinary);
    const stream = await openSse(server.url + "/api/events?frames=thread", { [ownerHeader]: owner, "sec-fetch-site": "same-origin" });
    streams.push(stream);
    await stream.until((frame) => frame.kind === "hello");
    const sent = await call({ ...server, owner }, "POST", `/api/bots/${bot}/messages`, { threadId: thread, text: "Persist this.", sendId: randomUUID() });
    assert.equal(sent.status, 202, JSON.stringify(sent.body));
    await stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === thread
      && frame.event.type === "turn.completed", 20_000);
    stream.close();
    await waitForExit(server.child, { signal: "SIGTERM", graceMs: 10_000 });
    assert.equal(server.child.exitCode, 0, String(server.child.signalCode));
    const database = new DatabaseSync(join(dir, "messages.db"), { readOnly: true });
    let rows;
    try {
      rows = database.prepare("SELECT json FROM messages WHERE thread_id = ? ORDER BY rowid")
        .all(thread).map(({ json }) => JSON.parse(json));
    } finally {
      database.close();
    }
    const label = new Map(rows.map((row, index) => [row.id, `row ${index}`]));
    return rows.map((row) => ({
      role: row.role,
      kind: row.kind,
      text: row.text,
      requestPending: row.requestPending,
      requestCancelled: row.requestCancelled,
      turnTerminal: row.turnTerminal,
      turnSucceeded: row.turnSucceeded,
      sendId: typeof row.sendId,
      parent: label.get(row.parentId) ?? null,
      requestOf: label.get(row.requestMessageId) ?? null,
    }));
  };
  const [node, rust] = await Promise.all(["node", "rust"].map((side) => trace(side)));
  assert.ok(node.some((row) => row.text === reply), JSON.stringify(node));
  assert.deepEqual(rust, node);
});

test("Claude sends with an idle follow-up flag or Data context match pinned Node", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const trace = async (side) => {
    const { root, children, streams } = await fixture(t, `omb-claude-idle-follow-${side}-`);
    const dir = join(root, "workspace");
    await mkdir(dir);
    const { bot, active: thread } = await seedWorkspace(dir, "seed-http");
    const owner = randomBytes(32).toString("base64url");
    const cli = join(root, "claude");
    const prompts = join(root, "prompts");
    const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
    const executable = [process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(quote).join(" ");
    await writeFile(cli, [
      "#!/bin/sh",
      `export FAKE_CLAUDE_STREAM_CADENCE=8:1 FAKE_CLAUDE_TOOL_CALLS='[]' FAKE_CLAUDE_PROMPTS=${quote(prompts)}`,
      `exec ${executable} "$@"`,
      "",
    ].join("\n"), { mode: 0o700 });
    await writeFile(join(dir, "config.json"), JSON.stringify({
      instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } },
    }));
    await mkdir(join(dir, "tmp"), { recursive: true });
    const server = side === "node"
      ? await startNode(children, dir, owner)
      : await startRust(children, dir, owner, { OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: process.env.PATH }, dispatchBinary);
    const stream = await openSse(server.url + "/api/events?frames=thread", { [ownerHeader]: owner, "sec-fetch-site": "same-origin" });
    streams.push(stream);
    await stream.until((frame) => frame.kind === "hello");
    const sends = [];
    for (const extra of [{ text: "Queued but idle.", followUp: "queue" }, { text: "About this card.", dataContext: { cardId: "c_1", draftSql: "select 1" } }]) {
      const sent = await call({ ...server, owner }, "POST", `/api/bots/${bot}/messages`, { threadId: thread, sendId: randomUUID(), ...extra });
      const { message } = sent.body ?? {};
      sends.push({ status: sent.status, queued: sent.body?.queued, dataContext: message?.dataContext, kind: message?.kind });
      await waitFor(() => {
        const reading = new DatabaseSync(join(dir, "messages.db"), { readOnly: true });
        try {
          const last = reading.prepare("SELECT json FROM messages WHERE thread_id = ? AND role = 'user' ORDER BY rowid DESC LIMIT 1").get(thread);
          return last !== undefined && JSON.parse(last.json).text === extra.text && JSON.parse(last.json).requestPending === false;
        } finally {
          reading.close();
        }
      }, 30_000);
    }
    stream.close();
    await waitForExit(server.child, { signal: "SIGTERM", graceMs: 10_000 });
    const database = new DatabaseSync(join(dir, "messages.db"), { readOnly: true });
    let rows;
    try {
      rows = database.prepare("SELECT json FROM messages WHERE thread_id = ? AND role = 'user' ORDER BY rowid")
        .all(thread).map(({ json }) => JSON.parse(json));
    } finally {
      database.close();
    }
    const asked = (await readFile(prompts, "utf8")).trim().split("\n").map((line) => JSON.parse(line));
    return {
      sends,
      userRows: rows.slice(-2).map((row) => ({ text: row.text, dataContext: row.dataContext, requestPending: row.requestPending })),
      prompts: asked.slice(-2).map((prompt, index) => {
        const content = prompt.message.content.replaceAll(`/private${root}`, root).replace(/Current time when this message was sent:[^\n]*\n\n/, "").replaceAll(root, "<root>").replaceAll(bot, "<bot>").replaceAll(thread, "<thread>");
        return index === 0 ? content : content.slice(content.indexOf("<data-context>"));
      }),
    };
  };
  const [node, rust] = await Promise.all(["node", "rust"].map((side) => trace(side)));
  assert.equal(node.sends[0].status, 202, JSON.stringify(node));
  assert.equal(node.sends[1].dataContext?.cardId, "c_1", JSON.stringify(node));
  assert.deepEqual(rust, node);
});

test("replies quote their message in the prompt and in later replays like pinned Node", {
  skip: process.platform === "win32", timeout: 180_000,
}, async (t) => {
  const trace = async (side) => {
    const { root, children, streams } = await fixture(t, `omb-claude-reply-${side}-`);
    const dir = join(root, "workspace");
    await mkdir(dir);
    const { bot, active: thread } = await seedWorkspace(dir, "seed-http");
    const owner = randomBytes(32).toString("base64url");
    const cli = join(root, "claude");
    const prompts = join(root, "prompts");
    const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
    await writeFile(cli, [
      "#!/bin/sh",
      `export FAKE_CLAUDE_STREAM_CADENCE=8:1 FAKE_CLAUDE_TOOL_CALLS='[]' FAKE_CLAUDE_PROMPTS=${quote(prompts)}`,
      `exec ${[process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(quote).join(" ")} "$@"`,
      "",
    ].join("\n"), { mode: 0o700 });
    await writeFile(join(dir, "config.json"), JSON.stringify({
      profile: { name: "  Ada " }, instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } },
    }));
    await mkdir(join(dir, "tmp"), { recursive: true });
    const server = side === "node"
      ? await startNode(children, dir, owner)
      : await startRust(children, dir, owner, { OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: process.env.PATH }, dispatchBinary);
    const api = { ...server, owner };
    const stream = await openSse(server.url + "/api/events?frames=thread", { [ownerHeader]: owner, "sec-fetch-site": "same-origin" });
    streams.push(stream);
    const used = new Set();
    const settled = async () => {
      const frame = await stream.until((entry) => !used.has(entry) && entry.kind === "runtime" && entry.event.type === "turn.completed", 60_000);
      used.add(frame);
    };
    const history = async () => (await call(api, "GET", `/api/threads/${thread}/messages`)).body.messages;
    const outcomes = [];
    const post = async (body, turn = true) => {
      const sent = await call(api, "POST", `/api/bots/${bot}/messages`, { threadId: thread, sendId: randomUUID(), ...body });
      outcomes.push({ status: sent.status, error: sent.body.error, quoted: typeof sent.body.message?.replyToId, text: sent.body.message?.text });
      if (turn) await settled();
      return sent.body.message;
    };
    const long = await post({ text: `Look  at\n<attached-image path="/a b.png" name="x" />, <attached-file path="/c"/>${" café 🎉".repeat(150)}` });
    const answer = (await history()).findLast((row) => row.role === "bot" && row.kind === "text");
    const sendId = randomUUID();
    const reply = await post({ text: "Why that?", replyToId: answer.id, sendId });
    await post({ text: "Why that?", replyToId: answer.id, sendId }, false);
    await post({ text: "Why that?", sendId }, false);
    await post({ text: "Why that?", replyToId: long.id, sendId }, false);
    await post({ text: "And mine?", replyToId: long.id, dataContext: { cardId: "c_1" } });
    await post({ text: "Gone.", replyToId: "missing" }, false);
    await post({ text: "Number.", replyToId: 4 }, false);
    await post({ text: "Empty.", replyToId: "" });
    const edited = await call(api, "POST", `/api/bots/${bot}/messages/${reply.id}/edit`, { threadId: thread, text: "Why this?", sendId: randomUUID() });
    outcomes.push({ status: edited.status, error: edited.body.error, quoted: typeof edited.body.message?.replyToId });
    await settled();
    const last = (await history()).findLast((row) => row.role === "user");
    const again = await call(api, "POST", `/api/bots/${bot}/messages`, { threadId: thread, sendId: randomUUID(), text: "Next." });
    outcomes.push({ status: again.status });
    await settled();
    const after = await call(api, "POST", `/api/bots/${bot}/messages/${again.body.message.id}/edit`, { threadId: thread, text: "Next again.", sendId: randomUUID() });
    outcomes.push({ status: after.status, parent: typeof after.body.message?.parentId, last: last.text });
    await settled();
    stream.close();
    await waitForExit(server.child, { signal: "SIGTERM", graceMs: 10_000 });
    const asked = (await readFile(prompts, "utf8")).trim().split("\n").map((line) => JSON.parse(line).message.content
      .replaceAll(`/private${root}`, root).replace(/Current time when this message was sent:[^\n]*\n\n/g, "")
      .replaceAll(root, "<root>").replaceAll(bot, "<bot>").replaceAll(thread, "<thread>")
      // Rust starts a new engine for each turn, so it repeats the per-turn instructions Node sends once.
      .replace(/^<system-reminder>[\s\S]*?<\/system-reminder>\n\n/, ""));
    return { outcomes, asked };
  };
  const [node, rust] = await Promise.all(["node", "rust"].map(trace));
  assert.deepEqual(node.outcomes.map(({ status }) => status), [202, 202, 202, 409, 409, 202, 404, 400, 202, 202, 202, 202], JSON.stringify(node.outcomes));
  assert.match(node.asked[1], /reply to an earlier message from Assistant/);
  assert.match(node.asked[2], /reply to an earlier message from Ada\.[\s\S]*\[image\], \[file\]/);
  assert.match(node.asked.at(-1), /\[replying to Assistant: “/);
  assert.deepEqual(rust, node);
});

async function claudeBusyTrace(t, side, { second, settle, tailOnly = false, bash, replayPadding = false }) {
  const { root, children, streams } = await fixture(t, `omb-claude-busy-${side}-`);
  const dir = join(root, "workspace");
  await mkdir(dir);
  const { bot, active: thread } = await seedWorkspace(dir, "seed-http");
  const owner = randomBytes(32).toString("base64url");
  const cli = join(root, "claude");
  const finish = join(root, "finish");
  const prompts = join(root, "prompts");
  const steers = join(root, "steers");
  const toolRelease = join(root, "tool-release");
  const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
  const executable = [process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(quote).join(" ");
  const replayFilter = join(root, "replay-padding.mjs");
  if (replayPadding) await writeFile(replayFilter, `
    import { createInterface } from "node:readline";
    for await (const line of createInterface({ input: process.stdin })) {
      let frame;
      try { frame = JSON.parse(line); } catch { console.log(line); continue; }
      if (frame.type === "user" && frame.isReplay) frame.message.content += "x".repeat(6 * 1024 * 1024);
      console.log(JSON.stringify(frame));
    }
  `);
  await writeFile(cli, [
    "#!/bin/sh",
    ...(replayPadding ? ["export FAKE_CLAUDE_VERSION=2.1.321"] : []),
    bash ? bigToolCalls(`while [ ! -f "${toolRelease}" ]; do sleep 0.01; done; ${bash}`) : "export FAKE_CLAUDE_TOOL_CALLS='[]'",
    "export FAKE_CLAUDE_MODE=slow FAKE_CLAUDE_STREAM_CADENCE=8:1",
    `export FAKE_CLAUDE_SLOW_FINISH_GATE=${quote(finish)} FAKE_CLAUDE_PROMPTS=${quote(prompts)} FAKE_CLAUDE_STEER_LOG=${quote(steers)}`,
    replayPadding ? `${executable} "$@" | ${quote(process.execPath)} ${quote(replayFilter)}` : `exec ${executable} "$@"`,
    "",
  ].join("\n"), { mode: 0o700 });
  await writeFile(join(dir, "config.json"), JSON.stringify({
    instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } },
  }));
  await mkdir(join(dir, "tmp"), { recursive: true });
  const server = side === "node"
    ? await startNode(children, dir, owner)
    : await startRust(children, dir, owner, { OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: process.env.PATH }, dispatchBinary);
  const stream = await openSse(server.url + "/api/events?frames=thread", { [ownerHeader]: owner, "sec-fetch-site": "same-origin" });
  streams.push(stream);
  await stream.until((frame) => frame.kind === "hello");
  const api = { ...server, owner };
  const first = await call(api, "POST", `/api/bots/${bot}/messages`, { threadId: thread, text: "First.", sendId: randomUUID() });
  assert.equal(first.status, 202, JSON.stringify(first.body));
  await waitFor(() => existsSync(prompts), 60_000);
  const rows = () => {
    const reading = new DatabaseSync(join(dir, "messages.db"), { readOnly: true });
    try {
      return reading.prepare("SELECT json FROM messages WHERE thread_id = ? ORDER BY rowid").all(thread).map(({ json }) => JSON.parse(json));
    } finally {
      reading.close();
    }
  };
  await waitFor(() => rows().some((row) => bash
    ? row.kind === "activity" && row.tool?.name === "Bash"
    : row.role === "bot" && row.kind === "text" && row.text === "hello from fake claude"), 20_000);
  const answer = await call(api, "POST", `/api/bots/${bot}/messages`, { threadId: thread, sendId: randomUUID(), ...(typeof second === "function" ? second(rows()) : second) });
  if (bash) await writeFile(toolRelease, "release");
  const context = { api, bot, thread, finish, prompts, steers, rows, stream };
  await settle(context);
  stream.close();
  await waitForExit(server.child, { signal: "SIGTERM", graceMs: 10_000 });
  const normalize = (text) => {
    const plain = text.replaceAll(`/private${root}`, root).replace(/Current time when this message was sent:[^\n]*\n\n/g, "").replaceAll(root, "<root>").replaceAll(bot, "<bot>").replaceAll(thread, "<thread>");
    return tailOnly ? plain.split("\n\n").at(-1) : plain;
  };
  const lines = async (file) => existsSync(file) ? (await readFile(file, "utf8")).trim().split("\n").filter(Boolean).map((line) => JSON.parse(line)) : [];
  const followups = () => {
    const reading = new DatabaseSync(join(dir, "messages.db"), { readOnly: true });
    try {
      return reading.prepare("SELECT kind, status FROM chat_followups ORDER BY rowid").all().map((row) => ({ ...row }));
    } finally {
      reading.close();
    }
  };
  const stored = rows();
  const label = new Map(stored.map((row, index) => [row.id, `row ${index}`]));
  return {
    answer: {
      status: answer.status,
      steered: answer.body?.steered,
      queued: answer.body?.queued,
      queueId: typeof answer.body?.queueId,
      message: answer.body?.message && { text: answer.body.message.text, steered: answer.body.message.steered, kind: answer.body.message.kind, role: answer.body.message.role },
    },
    rows: stored.filter((row) => row.kind === "text" || row.kind === "activity").map((row) => ({
      role: row.role,
      kind: row.kind,
      text: normalize(row.text ?? row.tool?.name ?? ""),
      steered: row.steered,
      requestPending: row.requestPending,
      requestCancelled: row.requestCancelled,
      turnTerminal: row.turnTerminal,
      sendId: typeof row.sendId,
      queueId: typeof row.queueId,
      replyTo: label.get(row.replyToId),
      parent: label.get(row.parentId) ?? null,
    })),
    steers: (await lines(steers)).map((line) => normalize(typeof line === "string" ? line : JSON.stringify(line))),
    prompts: (await lines(prompts)).map((prompt) => normalize(prompt.message.content)),
    followups: followups(),
  };
}

test("a bot whose conversation is read while its turn runs is still shown as working like pinned Node", {
  skip: process.platform === "win32", timeout: 180_000,
}, async (t) => {
  const watched = async (side) => {
    const shown = {};
    const state = (bot) => ({
      busy: bot.busy, activity: bot.activity,
      tasks: bot.tasks.map((task) => [task.busy, task.activity, Number.isFinite(task.turnStartedAt)]),
    });
    const settle = async ({ api, bot, thread, finish, steers, stream }) => {
      const read = async () => state((await call(api, "GET", "/api/bots?messages=1")).body.bots.find((one) => one.id === bot));
      await waitFor(() => existsSync(steers), 60_000);
      shown.before = await read();
      const seen = await call(api, "POST", `/api/bots/${bot}/read`, { threadId: thread });
      shown.answer = [seen.status, state(seen.body.bot)];
      shown.during = await read();
      await writeFile(finish, "ok");
      await stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === thread && frame.event.type === "turn.completed", 60_000);
      await waitFor(async () => !(await read()).busy, 20_000);
      shown.after = await read();
    };
    await claudeBusyTrace(t, side, { second: { text: "Second." }, settle });
    return shown;
  };
  const [node, rust] = await Promise.all(["node", "rust"].map(watched));
  assert.equal(node.during.activity, "working", JSON.stringify(node));
  assert.deepEqual(rust, node);
});

for (const [name, second] of [["a plain send", { text: "Second." }], ["followUp steer", { text: "Second.", followUp: "steer" }]]) {
  test(`Claude ${name} while a turn runs steers it like pinned Node`, {
    skip: process.platform === "win32", timeout: 180_000,
  }, async (t) => {
    const settle = async ({ finish, steers, stream, thread }) => {
      await waitFor(() => existsSync(steers), 60_000);
      await writeFile(finish, "ok");
      await stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === thread && frame.event.type === "turn.completed", 60_000);
    };
    const [node, rust] = await Promise.all(["node", "rust"].map((side) => claudeBusyTrace(t, side, { second, settle })));
    assert.equal(node.answer.status, 202, JSON.stringify(node));
    assert.equal(node.answer.steered, true, JSON.stringify(node));
    assert.deepEqual(node.rows.filter((row) => row.steered).map((row) => row.text), ["Second."]);
    assert.deepEqual(rust, node);
  });
}

for (const followUp of ["steer", "queue"]) {
  test(`a reply sent with followUp ${followUp} while a turn runs quotes its message like pinned Node`, {
    skip: process.platform === "win32", timeout: 180_000,
  }, async (t) => {
    const second = (rows) => ({ text: "About that.", followUp, replyToId: rows.findLast((row) => row.role === "bot" && row.kind === "text").id });
    const settle = async ({ finish, steers, stream, thread, rows }) => {
      if (followUp === "steer") await waitFor(() => existsSync(steers), 60_000);
      await writeFile(finish, "ok");
      if (followUp === "steer") await stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === thread && frame.event.type === "turn.completed", 60_000);
      else await waitFor(() => rows().filter((row) => row.role === "bot" && row.turnTerminal === true).length === 2, 60_000);
    };
    const [node, rust] = await Promise.all(["node", "rust"].map((side) => claudeBusyTrace(t, side, { second, settle, tailOnly: true })));
    assert.equal(node.answer.status, 202, JSON.stringify(node.answer));
    assert.ok(node.rows.some((row) => row.text === "About that." && row.replyTo), JSON.stringify(node.rows));
    const delivered = followUp === "steer" ? node.steers[0] : node.prompts.at(-1);
    assert.match(delivered, /reply to an earlier message from Assistant[\s\S]*hello from fake claude[\s\S]*About that\.$/);
    assert.deepEqual(rust, node);
  });
}

test("Claude acknowledges an oversized skipped steer replay through the runner", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const settle = async ({ finish, steers, stream, thread }) => {
    await waitFor(() => existsSync(steers), 60_000);
    await writeFile(finish, "ok");
    await stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === thread && frame.event.type === "turn.completed", 1800);
  };
  const trace = await claudeBusyTrace(t, "rust", { second: { text: "Second.", followUp: "steer" }, settle, replayPadding: true });
  assert.equal(trace.answer.status, 202);
  assert.deepEqual(trace.steers, ["Second."]);
  assert.equal(trace.rows.at(-1).turnTerminal, true, "settlement is persisted after backend shutdown");
});

for (const [sizeLabel, resultBytes] of [["200-byte", 200], ["12 MiB", bigBytes]]) {
  test(`Claude steers a turn while a ${sizeLabel} tool result streams like pinned Node`, {
    skip: process.platform === "win32", timeout: 180_000,
  }, async (t) => {
    const second = { text: "Second.", followUp: "steer" };
    const settle = async ({ finish, steers, stream, thread }) => {
      await waitFor(() => existsSync(steers), 60_000);
      await writeFile(finish, "ok");
      await stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === thread && frame.event.type === "turn.completed", 60_000);
    };
    const bash = `head -c ${resultBytes} /dev/zero | tr '\\0' x`;
    const [node, rust] = await Promise.all(["node", "rust"].map((side) => claudeBusyTrace(t, side, { second, settle, bash })));
    assert.equal(node.answer.status, 202, JSON.stringify(node));
    const summary = (trace) => ({
      answer: trace.answer,
      steers: trace.steers,
      rows: trace.rows,
    });
    assert.deepEqual(node.steers, ["Second."]);
    assert.deepEqual(summary(rust), summary(node));
  });
}

test("Claude queues a send while a turn runs and drains it afterwards like pinned Node", {
  skip: process.platform === "win32", timeout: 180_000,
}, async (t) => {
  const settle = async ({ finish, rows }) => {
    await writeFile(finish, "ok");
    await waitFor(() => rows().filter((row) => row.role === "bot" && row.turnTerminal === true).length === 2, 60_000);
  };
  const [node, rust] = await Promise.all(["node", "rust"].map((side) => claudeBusyTrace(t, side, { second: { text: "Second.", followUp: "queue" }, settle, tailOnly: true })));
  assert.equal(node.answer.status, 202, JSON.stringify(node));
  assert.equal(node.answer.queued, true, JSON.stringify(node));
  assert.equal(node.answer.queueId, "string", JSON.stringify(node));
  assert.deepEqual(node.rows.filter((row) => row.role === "user").map((row) => row.text), ["Persisted request", "First.", "Second."]);
  assert.deepEqual(rust, node);
});

test("Claude restarts a running turn with a follow-up like pinned Node", {
  skip: process.platform === "win32", timeout: 180_000,
}, async (t) => {
  const settle = async ({ finish, rows }) => {
    await waitFor(() => rows().some((row) => row.kind === "activity" && String(row.tool?.name).startsWith("stopped:")), 60_000);
    await writeFile(finish, "ok");
    await waitFor(() => rows().some((row) => row.role === "bot" && row.turnTerminal === true && row.turnSucceeded === true), 60_000);
  };
  const [node, rust] = await Promise.all(["node", "rust"].map((side) => claudeBusyTrace(t, side, { second: { text: "Second.", followUp: "restart" }, settle, tailOnly: true })));
  assert.equal(node.answer.status, 202, JSON.stringify(node));
  assert.equal(node.answer.queued, true, JSON.stringify(node));
  assert.ok(node.rows.some((row) => row.requestCancelled === true && row.text === "First."), JSON.stringify(node.rows));
  assert.deepEqual(rust, node);
});

test("a queued follow-up survives a backend crash and runs once after boot like pinned Node", {
  skip: process.platform === "win32", timeout: 240_000,
}, async (t) => {
  const trace = async (side) => {
    const { root, children, streams } = await fixture(t, `omb-claude-boot-queue-${side}-`);
    const dir = join(root, "workspace");
    await mkdir(dir);
    const { bot, active: thread } = await seedWorkspace(dir, "seed-http");
    const owner = randomBytes(32).toString("base64url");
    const cli = join(root, "claude");
    const finish = join(root, "finish");
    const launches = join(root, "launches.jsonl");
    const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
    const executable = [process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(quote).join(" ");
    await writeFile(cli, [
      "#!/bin/sh",
      "export FAKE_CLAUDE_MODE=slow FAKE_CLAUDE_TOOL_CALLS='[]' FAKE_CLAUDE_STREAM_CADENCE=8:1",
      `export FAKE_CLAUDE_SLOW_FINISH_GATE=${quote(finish)} FAKE_CLAUDE_LAUNCHES=${quote(launches)}`,
      `exec ${executable} "$@"`,
      "",
    ].join("\n"), { mode: 0o700 });
    await writeFile(join(dir, "config.json"), JSON.stringify({
      instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } },
    }));
    await mkdir(join(dir, "tmp"), { recursive: true });
    const start = async () => {
      const server = side === "node"
        ? await startNode(children, dir, owner)
        : await startRust(children, dir, owner, { OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: process.env.PATH }, dispatchBinary);
      const stream = await openSse(server.url + "/api/events?frames=thread", { [ownerHeader]: owner, "sec-fetch-site": "same-origin" });
      streams.push(stream);
      await stream.until((frame) => frame.kind === "hello");
      return { server: { ...server, owner }, stream };
    };
    const pids = async () => (await readFile(launches, "utf8").catch(() => "")).trim().split("\n")
      .filter(Boolean).map((line) => JSON.parse(line))
      .filter(({ argv }) => argv.includes("--session-id") || argv.includes("--resume")).map(({ pid }) => pid);
    const alive = (pid) => { try { process.kill(pid, 0); return true; } catch { return false; } };
    const rows = () => {
      const reading = new DatabaseSync(join(dir, "messages.db"), { readOnly: true });
      try {
        return reading.prepare("SELECT json FROM messages WHERE thread_id = ? ORDER BY rowid").all(thread).map(({ json }) => JSON.parse(json));
      } finally {
        reading.close();
      }
    };
    const first = await start();
    const sent = await call(first.server, "POST", `/api/bots/${bot}/messages`, { threadId: thread, text: "First.", sendId: randomUUID() });
    assert.equal(sent.status, 202, JSON.stringify(sent.body));
    await waitFor(async () => (await pids()).length === 1, 60_000);
    const [orphan] = await pids();
    t.after(() => { if (alive(orphan)) process.kill(orphan, "SIGKILL"); });
    const queued = await call(first.server, "POST", `/api/bots/${bot}/messages`, { threadId: thread, text: "Second.", sendId: randomUUID(), followUp: "queue" });
    assert.equal(queued.body?.queued, true, JSON.stringify(queued.body));
    first.stream.close();
    await waitForExit(first.server.child, { signal: "SIGKILL" });
    const second = await start();
    await waitFor(async () => (await pids()).length === 2, 60_000);
    await writeFile(finish, "ok");
    await waitFor(() => rows().some((row) => row.role === "bot" && row.turnTerminal === true && row.turnSucceeded === true && row.text.endsWith("Second.")), 60_000);
    second.stream.close();
    await waitForExit(second.server.child, { signal: "SIGTERM", graceMs: 10_000 });
    const reading = new DatabaseSync(join(dir, "messages.db"), { readOnly: true });
    let followups;
    try {
      followups = reading.prepare("SELECT kind, status FROM chat_followups ORDER BY rowid").all().map((row) => ({ ...row }));
    } finally {
      reading.close();
    }
    return {
      users: rows().filter((row) => row.role === "user").map((row) => ({ text: row.text, queueId: typeof row.queueId })),
      replies: rows().filter((row) => row.role === "bot" && row.kind === "text" && row.turnTerminal === true && row.turnSucceeded === true).map((row) => row.text.split("\n\n").at(-1).replace(/^reply to: /, "")),
      runs: (await pids()).length,
      followups,
    };
  };
  const [node, rust] = await Promise.all(["node", "rust"].map((side) => trace(side)));
  assert.deepEqual(node.users.map((row) => row.text), ["Persisted request", "First.", "Second."], JSON.stringify(node));
  assert.deepEqual(rust, node);
});

async function claudeQueueTrace(t, side, format, operate) {
  const { root, children, streams } = await fixture(t, `omb-claude-chip-${format}-${side}-`);
  const dir = join(root, "workspace");
  await mkdir(dir);
  const owner = randomBytes(32).toString("base64url");
  const cli = join(root, "claude");
  const finish = join(root, "finish");
  const prompts = join(root, "prompts");
  const steers = join(root, "steers");
  const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
  const executable = [process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(quote).join(" ");
  await writeFile(cli, [
    "#!/bin/sh",
    "export FAKE_CLAUDE_MODE=slow FAKE_CLAUDE_TOOL_CALLS='[]' FAKE_CLAUDE_STREAM_CADENCE=8:1",
    `export FAKE_CLAUDE_SLOW_FINISH_GATE=${quote(finish)} FAKE_CLAUDE_PROMPTS=${quote(prompts)} FAKE_CLAUDE_STEER_LOG=${quote(steers)}`,
    `exec ${executable} "$@"`,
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
    ({ bot, active: thread } = await seedWorkspace(dir, "seed-http"));
  } else {
    const prepared = await startNode(children, dir, owner);
    const first = (await call({ ...prepared, owner }, "GET", "/api/bots")).body.bots[0];
    const set = await call({ ...prepared, owner }, "PATCH", `/api/bots/${first.id}/model`, { instanceId: "claude", model: "claude-opus-5" });
    assert.equal(set.status, 200, JSON.stringify(set.body));
    await waitForExit(prepared.child, { signal: "SIGTERM", graceMs: 10_000 });
    ({ id: bot, threadId: thread } = first);
  }
  assert.equal(JSON.parse(await readFile(join(dir, "data-format.json"), "utf8")).format, format);
  const server = side === "node"
    ? await startNode(children, dir, owner)
    : await startRust(children, dir, owner, { OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: process.env.PATH }, dispatchBinary);
  const stream = await openSse(server.url + "/api/events?frames=thread", { [ownerHeader]: owner, "sec-fetch-site": "same-origin" });
  streams.push(stream);
  await stream.until((frame) => frame.kind === "hello");
  const api = { ...server, owner };
  const firstSend = randomUUID();
  const first = await call(api, "POST", `/api/bots/${bot}/messages`, { threadId: thread, text: "First.", sendId: firstSend });
  assert.equal(first.status, 202, JSON.stringify(first.body));
  await waitFor(() => existsSync(prompts), 60_000);
  const labels = new Map([[thread, "<thread>"], [bot, "<bot>"], [firstSend, "<send First.>"]]);
  const chips = [];
  for (const text of ["Second.", "Third."]) {
    const sendId = randomUUID();
    const queued = await call(api, "POST", `/api/bots/${bot}/messages`, { threadId: thread, text, sendId, followUp: "queue" });
    assert.equal(queued.body?.queued, true, JSON.stringify(queued.body));
    labels.set(queued.body.queueId, `<queue ${text}>`);
    labels.set(sendId, `<send ${text}>`);
    chips.push(queued.body.queueId);
  }
  await stream.until((frame) => frame.kind === "bot.queued" && frame.queues[thread]?.length === 2);
  const from = stream.frames.length;
  const rows = () => {
    const reading = new DatabaseSync(join(dir, "messages.db"), { readOnly: true });
    try {
      return reading.prepare("SELECT json FROM messages WHERE thread_id = ? ORDER BY rowid").all(thread).map(({ json }) => JSON.parse(json));
    } finally {
      reading.close();
    }
  };
  const ask = async (method, path, body, headers) => {
    const { status, body: answer } = await call(api, method, path, body, headers);
    return { request: `${method} ${path.replaceAll(bot, "<bot>").replace(/[\w-]+$|[\w-]+(?=\/steer$)/, (id) => labels.get(id) ?? "<other>")}`, status, body: answer };
  };
  const answers = await operate({ api, bot, thread, chips, ask, owner, finish, steers, stream, rows });
  stream.close();
  await waitForExit(server.child, { signal: "SIGTERM", graceMs: 10_000 });
  const relabel = (value) => JSON.parse(JSON.stringify(value), (key, entry) => {
    if (typeof entry === "string" && labels.has(entry)) return labels.get(entry);
    if (key === "queues" && entry && typeof entry === "object") {
      return Object.fromEntries(Object.entries(entry).map(([name, items]) => [labels.get(name) ?? name, items]));
    }
    return entry;
  });
  const rowShape = ({ id: _id, at: _at, parentId: _parent, ...row }) => row;
  const normalize = (text) => text.replaceAll(`/private${root}`, root).replace(/Current time when this message was sent:[^\n]*\n\n/g, "")
    .replaceAll(root, "<root>").replaceAll(bot, "<bot>").replaceAll(thread, "<thread>").split("\n\n").at(-1);
  const lines = async (file) => existsSync(file) ? (await readFile(file, "utf8")).trim().split("\n").filter(Boolean).map((line) => JSON.parse(line)) : [];
  const reading = new DatabaseSync(join(dir, "messages.db"), { readOnly: true });
  let followups;
  try {
    followups = reading.prepare("SELECT id, kind, owner_id, thread_id, send_id, status, payload FROM chat_followups ORDER BY rowid").all()
      .map(({ status, payload, ...row }) => ({ ...row, status, payload: status === "cancelled" ? payload : typeof payload }));
  } finally {
    reading.close();
  }
  const stored = rows();
  const index = new Map(stored.map((row, position) => [row.id, `row ${position}`]));
  return relabel({
    answers: answers.map(({ body, ...answer }) => ({
      ...answer,
      body: body?.messages ? { ...body, messages: body.messages.map(rowShape) } : body,
    })),
    frames: stream.frames.slice(from)
      .filter((frame) => frame.kind === "bot.queued" || (frame.kind === "message" && frame.threadId === thread && frame.message.role === "user"))
      .map((frame) => frame.kind === "bot.queued" ? { kind: frame.kind, queues: frame.queues } : { kind: frame.kind, message: rowShape(frame.message) }),
    rows: stored.filter((row) => row.kind === "text" || row.kind === "activity").map((row) => ({
      ...(row.role === "user" ? rowShape(row) : { role: row.role, kind: row.kind, text: normalize(row.text ?? row.tool?.name ?? "") }),
      parent: index.get(row.parentId) ?? null,
    })),
    steers: (await lines(steers)).map((line) => normalize(typeof line === "string" ? line : JSON.stringify(line))),
    prompts: (await lines(prompts)).map((prompt) => normalize(prompt.message.content)),
    followups,
  });
}

const refusedQueueCalls = (ask, method, path, owner) => Promise.all([
  ask(method, path, undefined, { "content-type": "application/json" }),
  ask(method, path, undefined, { [ownerHeader]: "x".repeat(43), "content-type": "application/json" }),
  ask(method, path, undefined, { [ownerHeader]: owner, origin: "https://elsewhere.example", "content-type": "application/json" }),
]);

for (const format of [2, 3]) {
  test(`Claude cancels a queued chip on a format ${format} directory like pinned Node`, {
    skip: process.platform === "win32", timeout: 240_000,
  }, async (t) => {
    const operate = async ({ bot, thread, chips: [second], ask, owner, finish, rows }) => {
      const path = `/api/bots/${bot}/queue/${second}`;
      const answers = [
        ...await refusedQueueCalls(ask, "DELETE", path, owner),
        await ask("DELETE", `/api/bots/${bot}/queue/${randomUUID()}`, { threadId: thread }),
        await ask("DELETE", `/api/bots/missing-bot/queue/${second}`, { threadId: thread }),
        await ask("DELETE", path, { threadId: "not a task" }),
        await ask("DELETE", path, { threadId: "missing-thread" }),
        await ask("DELETE", path, { threadId: thread }),
        await ask("DELETE", path, { threadId: thread }),
        await ask("POST", `${path}/steer`, { threadId: thread }),
      ];
      await writeFile(finish, "ok");
      await waitFor(() => rows().filter((row) => row.role === "bot" && row.turnTerminal === true).length === 2, 60_000);
      return answers;
    };
    const [node, rust] = await Promise.all(["node", "rust"].map((side) => claudeQueueTrace(t, side, format, operate)));
    assert.deepEqual(node.answers.slice(-3).map(({ status }) => status), [200, 404, 404], JSON.stringify(node.answers));
    assert.deepEqual(node.rows.filter((row) => row.role === "user").map((row) => row.text).slice(-2), ["First.", "Third."], JSON.stringify(node.rows));
    assert.equal(node.followups.find((row) => row.id === "<queue Second.>")?.status, "cancelled", JSON.stringify(node.followups));
    assert.deepEqual(rust, node);
  });

  test(`Claude steers a queued chip into the running turn on a format ${format} directory like pinned Node`, {
    skip: process.platform === "win32", timeout: 240_000,
  }, async (t) => {
    const operate = async ({ bot, thread, chips: [, third], ask, owner, finish, steers, stream }) => {
      const path = `/api/bots/${bot}/queue/${third}/steer`;
      const answers = [
        ...await refusedQueueCalls(ask, "POST", path, owner),
        await ask("POST", `/api/bots/${bot}/queue/${randomUUID()}/steer`, { threadId: thread }),
        await ask("POST", `/api/bots/missing-bot/queue/${third}/steer`, { threadId: thread }),
        await ask("POST", path, { threadId: "missing-thread" }),
        await ask("POST", path, { threadId: thread }),
        await ask("POST", path, { threadId: thread }),
        await ask("DELETE", `/api/bots/${bot}/queue/${third}`, { threadId: thread }),
      ];
      await waitFor(() => existsSync(steers), 60_000);
      await writeFile(finish, "ok");
      await stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === thread && frame.event.type === "turn.completed", 60_000);
      return answers;
    };
    const [node, rust] = await Promise.all(["node", "rust"].map((side) => claudeQueueTrace(t, side, format, operate)));
    const steered = node.answers.at(-3);
    assert.equal(steered.status, 200, JSON.stringify(node.answers));
    assert.equal(steered.body.steered, true, JSON.stringify(steered));
    assert.deepEqual(steered.body.queueIds, ["<queue Second.>", "<queue Third.>"]);
    assert.deepEqual(node.answers.slice(-2).map(({ status }) => status), [404, 404], JSON.stringify(node.answers));
    assert.deepEqual(node.rows.filter((row) => row.steered).map((row) => row.text), ["Second.", "Third."]);
    assert.deepEqual(rust, node);
  });
}

const shellRoutes = ["/api/routines", "/api/webhooks", "/api/brand", "/api/themes/active", "/api/announcements", "/api/app-triggers",
  "/api/connectors/connected", "/api/connectors/catalog", "/api/published-apps", "/api/phones", "/api/setup-import", "/api/live/call",
  "/api/auth/extension-login", "/api/auth/cli-login"];

async function shellReads(t, side, prepare) {
  const { root, children } = await fixture(t, `omb-shell-${side}-`);
  const dir = join(root, "workspace");
  await mkdir(dir);
  await prepare(dir);
  if (side === "rust") await writeFile(join(dir, "environment-id"), randomUUID() + "\n", { flag: "wx" }).catch(() => {});
  const owner = randomBytes(32).toString("base64url");
  const server = side === "node" ? await startNode(children, dir, owner)
    : await startRust(children, dir, owner, { HOME: root, PATH: process.env.PATH }, dispatchBinary);
  const seen = {};
  for (const path of shellRoutes) {
    const { status, body } = await call({ ...server, owner }, "GET", path);
    seen[path] = { status, body };
  }
  return seen;
}

for (const [name, prepare] of [["a seeded workspace", async (dir) => { await seedWorkspace(dir, "seed-http"); }]]) {
  test(`the chat UI's shell reads answer like pinned Node on ${name}`, { timeout: 180_000 }, async (t) => {
    const [node, rust] = await Promise.all(["node", "rust"].map((side) => shellReads(t, side, prepare)));
    for (const path of shellRoutes) assert.equal(node[path].status, 200, path);
    assert.equal(node["/api/webhooks"].body.ingress.available, true);
    assert.equal(rust["/api/webhooks"].body.ingress.available, false);
    const same = (seen) => {
      const copy = structuredClone(seen);
      delete copy["/api/webhooks"].body.ingress;
      delete copy["/api/brand"].body.file;
      return copy;
    };
    assert.deepEqual(same(rust), same(node));
  });
}

async function freshBots(t, side, reuse) {
  const { root, children } = await fixture(t, `omb-fresh-${side}-`);
  const dir = reuse ?? join(root, "workspace");
  if (!reuse) await mkdir(dir);
  const owner = randomBytes(32).toString("base64url");
  if (side === "rust") await writeFile(join(dir, "environment-id"), randomUUID() + "\n", { flag: "wx" }).catch(() => {});
  const server = side === "node" ? await startNode(children, dir, owner)
    : await startRust(children, dir, owner, { OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: dirname(process.execPath) }, dispatchBinary);
  const api = { ...server, owner };
  const bots = await waitFor(async () => {
    const { status, body } = await call(api, "GET", "/api/bots");
    return status === 200 && body.bots?.length ? body : false;
  }, 5_000);
  const thread = bots.bots[0].threadId;
  const messages = bots.bots[0].messages;
  server.child.kill("SIGTERM");
  await once(server.child, "exit");
  return { dir, bots, messages, thread };
}

const shape = (value) => JSON.parse(JSON.stringify(value, (key, item) =>
  typeof item === "string" && /^[0-9a-f]{8}-[0-9a-f]{4}-/.test(item) ? "<uuid>"
  : ["at", "createdAt", "updatedAt", "cursor", "writtenAt", "turnCompletedAt"].includes(key) ? "<time>" : item));

async function freshModel(t, side, engine) {
  const { root, children } = await fixture(t, `omb-model-${side}-`);
  const dir = join(root, "workspace");
  await mkdir(join(dir, "tmp"), { recursive: true });
  if (engine) {
    const cli = join(root, "claude");
    const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
    await writeFile(cli, [
      "#!/bin/sh",
      `export FAKE_CLAUDE_AUTH=${quote(engine === true ? "in" : engine)}`,
      `exec ${[process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(quote).join(" ")} "$@"`,
      "",
    ].join("\n"), { mode: 0o700 });
    await writeFile(join(dir, "config.json"), JSON.stringify({
      features: { smartSetupChoices: false },
      instances: { claude: { driver: "claudeAgent", displayName: "Verification fixture", config: { cli } } },
    }));
  }
  const owner = randomBytes(32).toString("base64url");
  if (side === "rust") await writeFile(join(dir, "environment-id"), randomUUID() + "\n");
  const server = side === "node" ? await startNode(children, dir, owner)
    : await startRust(children, dir, owner, { OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: dirname(process.execPath) }, dispatchBinary);
  const bots = await waitFor(async () => {
    const { status, body } = await call({ ...server, owner }, "GET", "/api/bots");
    return status === 200 && body.bots?.length ? body : false;
  }, 5_000);
  const served = bots.bots[0].modelSelection;
  server.child.kill("SIGTERM");
  await once(server.child, "exit");
  const stored = JSON.parse(await readFile(join(dir, "bots.json"), "utf8"))[0].modelSelection;
  return { served, stored };
}

for (const [name, engine, expected] of [
  ["a ready Claude", true, { instanceId: "claude", model: "claude-sonnet-5-5" }],
  ["a signed-out Claude", "out", { instanceId: "", model: "" }],
  ["no engine", false, { instanceId: "", model: "" }],
]) {
  test(`a fresh data directory with ${name} gets its model like pinned Node`, { timeout: 240_000 }, async (t) => {
    const node = await freshModel(t, "node", engine);
    const rust = await freshModel(t, "rust", engine);
    assert.deepEqual(node, { served: expected, stored: expected });
    assert.deepEqual(rust, node);
  });
}

test("a fresh data directory gets MausBot and its greeting like pinned Node", { timeout: 240_000 }, async (t) => {
  const node = await freshBots(t, "node");
  const rust = await freshBots(t, "rust");
  assert.equal(rust.bots.bots.length, 1);
  assert.equal(rust.bots.bots[0].name, "MausBot");
  const { busy, activity, ...served } = rust.bots.bots[0];
  assert.deepEqual([busy, activity], [false, "idle"]);
  assert.deepEqual(shape([served]), shape(node.bots.bots));
  assert.deepEqual(shape(rust.messages), shape(node.messages));
  for (const name of ["bots.json", "default-bot.json", "data-format.json"]) {
    assert.deepEqual(shape(JSON.parse(await readFile(join(rust.dir, name), "utf8"))), shape(JSON.parse(await readFile(join(node.dir, name), "utf8"))), name);
  }
});

test("Rust restarts on its own fresh data directory and keeps its bot", { timeout: 240_000 }, async (t) => {
  const first = await freshBots(t, "rust");
  const again = await freshBots(t, "rust", first.dir);
  assert.deepEqual(again.bots.bots.map(({ id, threadId }) => [id, threadId]), first.bots.bots.map(({ id, threadId }) => [id, threadId]));
  assert.deepEqual(shape(again.messages), shape(first.messages));
});

test("pinned Node opens a data directory first created by Rust and keeps its bot", { timeout: 240_000 }, async (t) => {
  const rust = await freshBots(t, "rust");
  const node = await freshBots(t, "node", rust.dir);
  assert.equal(node.bots.bots.length, 1);
  assert.equal(node.bots.bots[0].id, rust.bots.bots[0].id);
  assert.deepEqual(shape(node.messages), shape(rust.messages));
});

async function inlineDir(t, side) {
  const { root, children, streams } = await fixture(t, `omb-inline-${side}-`);
  const dir = join(root, "workspace");
  await mkdir(dir);
  const cli = join(root, "claude");
  const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
  const executable = [process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(quote).join(" ");
  await writeFile(cli, [
    "#!/bin/sh",
    "export FAKE_CLAUDE_STREAM_CADENCE=8:1 FAKE_CLAUDE_TOOL_CALLS='[]'",
    `export FAKE_CLAUDE_REPLIES=${quote(JSON.stringify(["Persisted reply."]))}`,
    `exec ${executable} "$@"`,
    "",
  ].join("\n"), { mode: 0o700 });
  await writeFile(join(dir, "config.json"), JSON.stringify({
    features: { smartSetupChoices: false },
    instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } },
  }));
  await mkdir(join(dir, "tmp"), { recursive: true });
  const owner = randomBytes(32).toString("base64url");
  return { root, dir, children, streams, owner };
}

async function inlineSend(t, side, { fresh = false } = {}) {
  const { root, dir, children, streams, owner } = await inlineDir(t, side);
  let first;
  if (!fresh) {
    const prepared = await startNode(children, dir, owner);
    first = (await call({ ...prepared, owner }, "GET", "/api/bots")).body.bots[0];
    const set = await call({ ...prepared, owner }, "PATCH", `/api/bots/${first.id}/model`, { instanceId: "claude", model: "claude-opus-5" });
    assert.equal(set.status, 200, JSON.stringify(set.body));
    await waitForExit(prepared.child, { signal: "SIGTERM", graceMs: 10_000 });
  } else if (side === "rust") {
    await writeFile(join(dir, "environment-id"), randomUUID() + "\n");
  }
  const server = side === "node"
    ? await startNode(children, dir, owner)
    : await startRust(children, dir, owner, { OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: fresh ? dirname(process.execPath) : process.env.PATH }, dispatchBinary);
  first ??= (await call({ ...server, owner }, "GET", "/api/bots")).body.bots[0];
  const stream = await openSse(server.url + "/api/events?frames=thread", { [ownerHeader]: owner, "sec-fetch-site": "same-origin" });
  streams.push(stream);
  await stream.until((frame) => frame.kind === "hello");
  const { id: bot, threadId: thread } = first;
  const sent = await call({ ...server, owner }, "POST", `/api/bots/${bot}/messages`, { threadId: thread, text: "Persist this.", sendId: randomUUID() });
  await stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === thread && frame.event.type === "turn.completed", 20_000).catch(() => {});
  stream.close();
  await waitForExit(server.child, { signal: "SIGTERM", graceMs: 10_000 });
  const database = new DatabaseSync(join(dir, "messages.db"), { readOnly: true });
  let rows;
  try {
    rows = database.prepare("SELECT json FROM messages WHERE thread_id = ? ORDER BY rowid").all(thread).map(({ json }) => JSON.parse(json));
  } finally {
    database.close();
  }
  const bots = JSON.parse(await readFile(join(dir, "bots.json"), "utf8"));
  return { dir, bot, thread, sent, rows, bots, files: (await readdir(dir)).sort() };
}

const inlineShape = (result) => {
  const { tasks, ...bot } = result.bots[0];
  const [task] = tasks;
  const at = new Map(result.rows.map((row) => [row.id, row.at]));
  const user = result.rows.find((row) => row.role === "user");
  return {
    status: result.sent.status,
    rows: result.rows.map((row) => ({ role: row.role, kind: row.kind, text: row.text, turnSucceeded: row.turnSucceeded })),
    bot: { name: bot.name, model: bot.modelSelection, mainThreadKept: bot.mainThreadKept?.id === bot.threadId },
    task: {
      title: task.title, titleFromFirstMessage: task.titleFromFirstMessage, titleMode: task.titleMode,
      askedAt: task.askedAt === user.at, cwd: task.cwd?.endsWith(`/task-workspaces/${bot.id}/${task.threadId}`),
      lastInstanceId: task.lastInstanceId, cursors: Object.keys(task.resumeCursors ?? {}),
    },
    at: at.size,
  };
};

test("Claude send on a format 2 directory writes the rows and task fields pinned Node writes", {
  skip: process.platform === "win32", timeout: 240_000,
}, async (t) => {
  const node = await inlineSend(t, "node");
  const rust = await inlineSend(t, "rust");
  assert.equal(node.sent.status, 202);
  assert.equal(JSON.parse(await readFile(join(rust.dir, "data-format.json"), "utf8")).format, 2);
  assert.deepEqual(inlineShape(rust), inlineShape(node));
});

async function describeClaude(t, side, auth) {
  const { root, children } = await fixture(t, `omb-instances-${side}-`);
  const dir = join(root, "workspace");
  await mkdir(join(dir, "tmp"), { recursive: true });
  const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
  const log = join(root, "version-calls");
  if (auth !== undefined) {
    const cli = join(root, "claude");
    await writeFile(cli, [
      "#!/bin/sh",
      `if [ "$1" = "--version" ]; then echo x >> ${quote(log)}; fi`,
      `export FAKE_CLAUDE_AUTH=${quote(auth)}`,
      `exec ${[process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(quote).join(" ")} "$@"`,
      "",
    ].join("\n"), { mode: 0o700 });
    await writeFile(join(dir, "config.json"), JSON.stringify({
      features: { smartSetupChoices: false },
      instances: { claude: { driver: "claudeAgent", displayName: "Verification fixture", config: { cli } } },
    }));
  }
  const owner = randomBytes(32).toString("base64url");
  if (side === "rust") await writeFile(join(dir, "environment-id"), randomUUID() + "\n");
  const server = side === "node" ? await startNode(children, dir, owner)
    : await startRust(children, dir, owner, { OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: dirname(process.execPath) }, dispatchBinary);
  const api = { ...server, owner };
  await waitFor(async () => (await call(api, "GET", "/api/bots")).status === 200, 5_000);
  const { status, body } = await call(api, "GET", "/api/instances?fresh=1");
  const claude = body.instances?.find((row) => row.instanceId === "claude");
  const calls = async () => (await readFile(log, "utf8").catch(() => "")).split("\n").filter(Boolean).length;
  const beforePlain = await calls();
  const again = [await call(api, "GET", "/api/instances"), await call(api, "GET", "/api/instances")];
  const afterPlain = await calls() - beforePlain;
  await call(api, "GET", "/api/instances?fresh=1");
  const afterFresh = await calls();
  await waitForExit(server.child, { signal: "SIGTERM", graceMs: 10_000 });
  const { state, version, billing, authenticated, account } = claude?.snapshot ?? {};
  return {
    shape: { status, state, version, billing, authenticated, account, models: claude?.models?.default },
    plain: again.map(({ body: later }) => later.instances.find((row) => row.instanceId === "claude").snapshot.state),
    afterPlain, afterFresh: afterFresh - beforePlain,
  };
}

for (const [name, auth] of [["a signed-in fake Claude", "in"], ["a signed-out fake Claude", "out"], ["a Claude whose auth status is unsupported", "unsupported"], ["a Claude on an API key", "api-key"], ["no Claude", undefined]]) {
  test(`/api/instances describes ${name} like pinned Node`, { timeout: 240_000 }, async (t) => {
    const node = await describeClaude(t, "node", auth);
    const rust = await describeClaude(t, "rust", auth);
    assert.equal(node.shape.state, auth === undefined ? "unavailable" : "available", JSON.stringify(node.shape));
    assert.deepEqual(rust.shape, node.shape);
  });
}

test("/api/instances reads the Claude CLI once until a fresh read", { timeout: 120_000 }, async (t) => {
  const rust = await describeClaude(t, "rust", "in");
  assert.deepEqual(rust.plain, ["available", "available"]);
  assert.equal(rust.afterPlain, 0);
  assert.equal(rust.afterFresh, 1);
});

async function snapshotTail(t, sparse) {
  const read = async (side) => {
    const { root, dir, children, owner } = await inlineDir(t, side);
    const prepared = await startNode(children, dir, owner);
    const first = (await call({ ...prepared, owner }, "GET", "/api/bots")).body.bots[0];
    await waitForExit(prepared.child, { signal: "SIGTERM", graceMs: 10_000 });
    const database = new DatabaseSync(join(dir, "messages.db"));
    try {
      const last = database.prepare("SELECT id, at FROM messages WHERE thread_id = ? ORDER BY at DESC LIMIT 1").get(first.threadId);
      const insert = database.prepare("INSERT INTO messages (thread_id, id, at, role, kind, text, json) VALUES (?, ?, ?, ?, 'text', ?, ?)");
      let parent = last.id;
      for (let index = 0; index < 120; index++) {
        const id = `bulk-${String(index).padStart(3, "0")}`;
        const person = sparse ? index === 0 : index % 3 === 2;
        const row = { id, at: last.at + 1 + index, role: person ? "user" : "bot", kind: "text", text: `Line ${index}`, parentId: parent };
        insert.run(first.threadId, id, row.at, row.role, row.text, JSON.stringify(row));
        parent = id;
      }
      database.prepare("UPDATE thread_state SET active_leaf_id = ? WHERE thread_id = ?").run(parent, first.threadId);
    } finally {
      database.close();
    }
    if (side === "rust") await writeFile(join(dir, "environment-id"), randomUUID() + "\n");
    const server = side === "node" ? await startNode(children, dir, owner)
      : await startRust(children, dir, owner, { OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: dirname(process.execPath) }, dispatchBinary);
    const seen = {};
    for (const query of ["messages=200&tail=50", "messages=100&tail=40", `messages=200&tail=50&open=${first.id}`, "messages=200&tail=20"]) {
      const { status, body } = await call({ ...server, owner }, "GET", `/api/bots?${query}`);
      const rows = body.bots?.[0]?.messages;
      seen[query.replace(first.id, "BOT")] = { status, count: rows?.length, hasMore: body.bots?.[0]?.hasMore, first: rows?.[0]?.id?.startsWith("bulk-") ? rows[0].id : undefined, last: rows?.at(-1)?.id };
    }
    await waitForExit(server.child, { signal: "SIGTERM", graceMs: 10_000 });
    return seen;
  };
  return [await read("node"), await read("rust")];
}

test("a snapshot with a tail above 20 pages each unopened bot like pinned Node", { timeout: 240_000 }, async (t) => {
  const [node, rust] = await snapshotTail(t, false);
  assert.deepEqual(Object.values(node).map(({ status, count }) => [status, count]), [[200, 50], [200, 40], [200, 121], [200, 20]]);
  assert.deepEqual(rust, node);
});

test("an unopened bot snapshot retains an older person line like pinned Node", { timeout: 240_000 }, async (t) => {
  const [node, rust] = await snapshotTail(t, true);
  assert.deepEqual(Object.values(node).map(({ status, count }) => [status, count]), [[200, 120], [200, 40], [200, 121], [200, 120]]);
  assert.deepEqual(rust, node);
});

test("a send with no model answers 409 and writes nothing like pinned Node", { timeout: 240_000 }, async (t) => {
  const attempt = async (side) => {
    const { root, children } = await fixture(t, `omb-nomodel-${side}-`);
    const dir = join(root, "workspace");
    await mkdir(join(dir, "tmp"), { recursive: true });
    const owner = randomBytes(32).toString("base64url");
    if (side === "rust") await writeFile(join(dir, "environment-id"), randomUUID() + "\n");
    const server = side === "node" ? await startNode(children, dir, owner)
      : await startRust(children, dir, owner, { OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: dirname(process.execPath) }, dispatchBinary);
    const api = { ...server, owner };
    const bot = await waitFor(async () => {
      const { status, body } = await call(api, "GET", "/api/bots");
      return status === 200 && body.bots?.length ? body.bots[0] : false;
    }, 5_000);
    const sent = await call(api, "POST", `/api/bots/${bot.id}/messages`, { threadId: bot.threadId, text: "Hello?", sendId: randomUUID() });
    const after = (await call(api, "GET", "/api/bots")).body.bots[0].messages.length;
    server.child.kill("SIGTERM");
    await once(server.child, "exit");
    return { status: sent.status, body: sent.body, unchanged: after === bot.messages.length };
  };
  const node = await attempt("node");
  const rust = await attempt("rust");
  assert.equal(node.status, 409, JSON.stringify(node.body));
  assert.equal(node.unchanged, true);
  assert.deepEqual(rust, node);
});

for (const format of [2, 3]) {
  test(`a send to a removed provider is refused before storage on format ${format}`, {
    skip: process.platform === "win32", timeout: 45_000,
  }, async (t) => {
    const attempt = async (side) => {
      const { api, bot, thread } = await claudeAskRig(t, side, {
        seedMode: format === 2 ? "seed-history-inline" : "seed-http",
        prepare: async ({ dir }) => {
          const path = join(dir, "config.json");
          const config = JSON.parse(await readFile(path, "utf8"));
          config.instances = { replacement: config.instances.claude };
          await writeFile(path, JSON.stringify(config));
        },
      });
      const page = `/api/threads/${thread}/messages`;
      const before = await call(api, "GET", page);
      const response = await call(api, "POST", `/api/bots/${bot}/messages`, {
        threadId: thread, text: "Refuse the removed provider", sendId: randomUUID(),
      });
      return { response, unchanged: JSON.stringify(await call(api, "GET", page)) === JSON.stringify(before) };
    };
    const expected = await attempt("node");
    assert.deepEqual(expected, {
      response: { status: 409, body: { error: 'provider instance "claude" is unavailable — pick another model in settings' } },
      unchanged: true,
    });
    assert.deepEqual(await attempt("rust"), expected);
  });
}

test("a send on a fresh data directory with a ready Claude matches pinned Node", {
  skip: process.platform === "win32", timeout: 240_000,
}, async (t) => {
  const node = await inlineSend(t, "node", { fresh: true });
  const rust = await inlineSend(t, "rust", { fresh: true });
  assert.equal(node.sent.status, 202, JSON.stringify(node.sent.body));
  const shape = (result) => ({ ...inlineShape(result), model: result.bots[0].modelSelection });
  assert.deepEqual(shape(rust), shape(node));
  assert.equal(shape(node).model.instanceId, "claude");
});

test("boot model fill ranks native engines using current tested-ai results", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const { root, children } = await fixture(t, "omb-boot-tested-ai-");
  const instances = {
    antigravity: { driver: "antigravityAgent" },
    grokBuild: { driver: "grokBuild", config: { model: "fixture model", cli: "fake-grok" } },
  };
  const snapshot = { state: "available", authenticated: true };
  const signIn = JSON.stringify(["available", true, null, null, null, false, false]);
  const identity = ({ driver, config }) => createHash("sha256")
    .update(JSON.stringify([driver, config ?? null, {}])).digest("hex").slice(0, 16);
  const at = Date.now();
  const passed = { key: `${signIn}|${identity(instances.grokBuild)}`, at, state: "passed", misses: 0 };
  const cases = [
    ["current check", passed, "grokBuild"],
    ["expired check", { ...passed, at: at - DAY }, "antigravity"],
    ["old config", { ...passed, key: `${signIn}|${identity({ ...instances.grokBuild, config: null })}` }, "antigravity"],
    ["old sign-in", { ...passed, key: passed.key.replace("true", "false") }, "antigravity"],
  ];
  for (const [name, check, expected] of cases) {
    const dir = join(root, name);
    const providers = join(dir, "providers");
    await mkdir(providers, { recursive: true });
    await writeFile(join(dir, "environment-id"), randomUUID() + "\n");
    await writeFile(join(dir, "config.json"), JSON.stringify({ instances }, null, 2));
    await writeFile(join(providers, "engine-status.json"), JSON.stringify({
      engines: Object.entries(instances).map(([instanceId, entry]) => ({
        instanceId, driverKind: entry.driver, cli: entry.config?.cli, snapshot,
      })),
    }));
    await writeFile(join(providers, "ai-checks.json"), JSON.stringify({ results: { grokBuild: check } }));
    const owner = randomBytes(32).toString("base64url");
    const server = await startRust(children, dir, owner, { OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: dirname(process.execPath) });
    const { status, body } = await call({ ...server, owner }, "GET", "/api/bots");
    assert.equal(status, 200, name);
    assert.equal(body.bots[0].modelSelection.instanceId, expected, name);
    await waitForExit(server.child, { signal: "SIGTERM" });
  }
});

async function inlineEdits(t, side, operate, { dispatch = true, reopen = false } = {}) {
  const { root, dir, children, streams, owner } = await inlineDir(t, side);
  const prepared = await startNode(children, dir, owner);
  const node = { ...prepared, owner };
  const main = (await call(node, "GET", "/api/bots")).body.bots[0];
  const bot = main.id;
  const set = await call(node, "PATCH", `/api/bots/${bot}/model`, { instanceId: "claude", model: "claude-opus-5" });
  assert.equal(set.status, 200, JSON.stringify(set.body));
  const created = await call(node, "POST", `/api/bots/${bot}/tasks`, {});
  assert.equal(created.status, 201, JSON.stringify(created.body));
  const second = created.body.bot.threadId;
  const stream = await openSse(prepared.url + "/api/events?frames=thread", { [ownerHeader]: owner, "sec-fetch-site": "same-origin" });
  streams.push(stream);
  await stream.until((frame) => frame.kind === "hello");
  const sent = await call(node, "POST", `/api/bots/${bot}/messages`, { threadId: second, text: "Second one.", sendId: randomUUID() });
  assert.equal(sent.status, 202, JSON.stringify(sent.body));
  await stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === second && frame.event.type === "turn.completed", 20_000);
  stream.close();
  const back = await call(node, "POST", `/api/bots/${bot}/tasks/${main.threadId}?messages=0`);
  assert.equal(back.status, 200, JSON.stringify(back.body));
  await waitForExit(prepared.child, { signal: "SIGTERM", graceMs: 10_000 });
  if (side === "rust") await writeFile(join(dir, "environment-id"), randomUUID() + "\n");
  const server = side === "node"
    ? await startNode(children, dir, owner)
    : await startRust(children, dir, owner, {
        ...(dispatch ? { OMB_CLAUDE_DISPATCH: "1" } : {}), HOME: root, PATH: process.env.PATH,
      }, dispatch ? dispatchBinary : binary);
  const api = { ...server, owner };
  const done = await operate(api, { bot, main: main.threadId, second });
  await waitForExit(server.child, { signal: "SIGTERM", graceMs: 10_000 });
  const bots = JSON.parse(await readFile(join(dir, "bots.json"), "utf8"));
  const record = bots.find((row) => row.id === bot);
  const pick = (task) => ({ title: task.title, pinned: task.pinned, unread: task.unread, read: task.lastReadMessageId !== undefined });
  let reopenedTasks;
  if (reopen) {
    const resumed = await startNode(children, dir, owner);
    const snapshot = await call({ ...resumed, owner }, "GET", "/api/bots");
    assert.equal(snapshot.status, 200, JSON.stringify(snapshot.body));
    const reopened = snapshot.body.bots.find((row) => row.id === bot);
    assert.equal(reopened.threadId, record.threadId);
    reopenedTasks = reopened.tasks.map(pick);
  }
  return {
    done,
    selected: record.threadId === second ? "second" : record.threadId === main.threadId ? "main" : "other",
    kept: record.mainThreadKept?.id === main.threadId ? "main" : record.mainThreadKept?.id === second ? "second" : null,
    tasks: Object.fromEntries(record.tasks.map((task) => [task.threadId === second ? "second" : "main", pick(task)])),
    ...(reopen ? { reopenedTasks } : {}),
  };
}

const edited = async (api, ids, method, path, body) => {
  const { status, body: answer } = await call(api, method, path, body);
  const name = (id) => (id === ids.main ? "main" : id === ids.second ? "second" : id);
  return { status, thread: name(answer?.bot?.threadId), error: answer?.error, task: answer?.task && { title: answer.task.title, pinned: answer.task.pinned } };
};

test("marking a conversation read on a format 2 directory matches pinned Node", {
  skip: process.platform === "win32", timeout: 240_000,
}, async (t) => {
  const operate = async (api, ids) => {
    const { bot, second } = ids;
    const before = (await call(api, "GET", "/api/bots")).body.bots[0].tasks.find((task) => task.threadId === second).unread;
    const result = await edited(api, ids, "POST", `/api/bots/${bot}/read`, { threadId: second });
    const after = (await call(api, "GET", "/api/bots")).body.bots[0].tasks.find((task) => task.threadId === second).unread;
    return { before, result, after };
  };
  const node = await inlineEdits(t, "node", operate);
  const rust = await inlineEdits(t, "rust", operate);
  assert.equal(node.done.before, true);
  assert.equal(node.done.after, false);
  assert.deepEqual(rust, node);
});

test("changing a conversation on a format 2 directory matches pinned Node", {
  skip: process.platform === "win32", timeout: 240_000,
}, async (t) => {
  const operate = async (api, ids) => {
    const { bot, second } = ids;
    return {
    rename: await edited(api, ids, "PATCH", `/api/bots/${bot}/tasks/${second}`, { title: "Renamed", pinned: true }),
    unknown: await edited(api, ids, "PATCH", `/api/bots/${bot}/tasks/${second}`, { colour: "red" }),
    missing: await edited(api, ids, "PATCH", `/api/bots/${bot}/tasks/nope`, { title: "x" }),
  };
  };
  const node = await inlineEdits(t, "node", operate);
  const rust = await inlineEdits(t, "rust", operate);
  assert.equal(node.tasks.second.title, "Renamed");
  assert.equal(node.tasks.second.pinned, true);
  assert.deepEqual(rust, node);
});

test("switching a conversation on a format 2 directory and back matches pinned Node", {
  skip: process.platform === "win32", timeout: 240_000,
}, async (t) => {
  const operate = async (api, ids) => {
    const { bot, main, second } = ids;
    return {
    toSecond: await edited(api, ids, "POST", `/api/bots/${bot}/tasks/${second}?messages=0`),
    back: await edited(api, ids, "POST", `/api/bots/${bot}/tasks/${main}?messages=0`),
    toSecondAgain: await edited(api, ids, "POST", `/api/bots/${bot}/tasks/${second}?messages=0`),
    missing: await edited(api, ids, "POST", `/api/bots/${bot}/tasks/nope?messages=0`),
  };
  };
  const node = await inlineEdits(t, "node", operate);
  const rust = await inlineEdits(t, "rust", operate);
  assert.equal(node.selected, "second");
  assert.equal(node.done.back.thread, node.done.back.thread);
  assert.deepEqual(rust, node);
});

test("format 2 desktop task metadata, read and selection match pinned Node with dispatch off", {
  skip: process.platform === "win32", timeout: 240_000,
}, async (t) => {
  const operate = async (api, ids) => {
    const { bot, second } = ids;
    const path = `/api/bots/${bot}/tasks/${second}`;
    const task = async () => (await call(api, "GET", "/api/bots")).body.bots[0].tasks.find((row) => row.threadId === second);
    const before = (await task()).unread;
    const patch = await edited(api, ids, "PATCH", path, { title: "Dispatch off", pinned: true });
    const mark = await edited(api, ids, "POST", `/api/bots/${bot}/read`, { threadId: second });
    const after = (await task()).unread;
    const selection = await edited(api, ids, "POST", `${path}?messages=0`);
    return { before, patch, mark, after, selection };
  };
  const options = { dispatch: false, reopen: true };
  const node = await inlineEdits(t, "node", operate, options);
  const rust = await inlineEdits(t, "rust", operate, options);
  assert.equal(node.done.before, true);
  assert.equal(node.done.after, false);
  assert.equal(node.selected, "second");
  assert.equal(node.tasks.second.title, "Dispatch off");
  assert.equal(node.tasks.second.pinned, true);
  assert.deepEqual(rust, node);
});

test("pinned Node opens a format 2 directory after Rust sent in it and its mirror verifies", {
  skip: process.platform === "win32", timeout: 240_000,
}, async (t) => {
  const rust = await inlineSend(t, "rust");
  const { children } = await fixture(t, "omb-inline-switchback-");
  const owner = randomBytes(32).toString("base64url");
  const server = await startNode(children, rust.dir, owner);
  const api = { ...server, owner };
  const bots = (await call(api, "GET", "/api/bots")).body.bots;
  const task = bots[0].tasks.find((entry) => entry.threadId === rust.thread);
  assert.equal(bots[0].messages.filter((row) => row.role === "bot" && row.kind === "text").at(-1).text, "Persisted reply.");
  assert.equal(task.threadId, rust.thread);
  const verified = await waitFor(() => {
    let db;
    try {
      db = new DatabaseSync(join(rust.dir, "registry.db"), { readOnly: true });
      const row = db.prepare("SELECT value FROM registry_meta WHERE key = 'verify'").get();
      const verify = row && JSON.parse(row.value);
      return verify?.passes >= 1 ? verify : false;
    } catch {
      return false;
    } finally {
      db?.close();
    }
  }, 60_000);
  assert.equal(verified.mismatches, 0);
  const again = await call(api, "POST", `/api/bots/${bots[0].id}/messages`, { threadId: rust.thread, text: "Second.", sendId: randomUUID() });
  assert.equal(again.status, 202, JSON.stringify(again.body));
});

test("Claude release dispatch registers the hook endpoint like pinned Node", {
  skip: process.platform === "win32", timeout: 90_000,
}, async (t) => {
  const trace = async (side) => {
    const { root, children, streams } = await fixture(t, `omb-claude-hook-${side}-`);
    const dir = join(root, "workspace");
    await mkdir(dir);
    const { bot, active: thread } = await seedWorkspace(dir, "seed-http");
    const owner = randomBytes(32).toString("base64url");
    const cli = join(root, "claude");
    const capture = join(root, "capture");
    const finish = join(root, "finish");
    await mkdir(capture);
    const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
    const executable = [process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(quote).join(" ");
    await writeFile(cli, [
      "#!/bin/sh",
      `settings=$(printf '%s\\n' "$@" | /usr/bin/awk 'seen{print;exit} /^--settings$/{seen=1}')`,
      `mcp=$(printf '%s\\n' "$@" | /usr/bin/awk 'seen{print;exit} /^--mcp-config$/{seen=1}')`,
      'case "$*" in *stream-json*)',
      '  if [ -n "$settings" ]; then',
      `  printf '%s\\n' "$@" > ${quote(join(capture, "args"))}`,
      `  /bin/cp "$settings" ${quote(join(capture, "settings.json"))} 2> ${quote(join(capture, "cp-error"))}`,
      `  /bin/cp "$mcp" ${quote(join(capture, "mcp.json"))}`,
      '  waited=0',
      '  while [ -n "$OMB_HOOK_TOKEN_FILE" ] && [ ! -s "$OMB_HOOK_TOKEN_FILE" ] && [ "$waited" -lt 100 ]; do /bin/sleep 0.05; waited=$((waited + 1)); done',
      `  [ -n "$OMB_HOOK_TOKEN_FILE" ] && /bin/cp "$OMB_HOOK_TOKEN_FILE" ${quote(join(capture, "token"))}`,
      `  printf '%s\\n' "$OMB_HOOK_URL" > ${quote(join(capture, "url"))}`,
      '  fi',
      "  ;;",
      "esac",
      "export FAKE_CLAUDE_MODE=slow FAKE_CLAUDE_TOOL_CALLS='[]'",
      `export FAKE_CLAUDE_SLOW_FINISH_GATE=${quote(finish)}`,
      `exec ${executable} "$@"`,
      "",
    ].join("\n"), { mode: 0o700 });
    await writeFile(join(dir, "config.json"), JSON.stringify({
      instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } },
    }));
    await mkdir(join(dir, "tmp"), { recursive: true });
    const server = side === "node"
      ? await startNode(children, dir, owner)
      : await startRust(children, dir, owner, { OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: process.env.PATH }, dispatchBinary);
    const stream = await openSse(server.url + "/api/events?frames=thread", { [ownerHeader]: owner, "sec-fetch-site": "same-origin" });
    streams.push(stream);
    await stream.until((frame) => frame.kind === "hello");
    const sent = await call({ ...server, owner }, "POST", `/api/bots/${bot}/messages`, { threadId: thread, text: "Hook me.", sendId: randomUUID() });
    assert.equal(sent.status, 202, JSON.stringify(sent.body));
    await stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === thread && frame.event.type === "turn.started");
    await waitFor(() => stat(join(capture, "url")).then(() => true, () => false), 15_000);
    const settings = JSON.parse(await readFile(join(capture, "settings.json"), "utf8").catch(async () => {
      throw new Error("no settings file captured: " + await readFile(join(capture, "cp-error"), "utf8").catch(() => "(no cp error file)"));
    }));
    const mcp = JSON.parse(await readFile(join(capture, "mcp.json"), "utf8")).mcpServers;
    const agentsEnv = mcp.agents.env;
    const url = (await readFile(join(capture, "url"), "utf8")).trim();
    const token = (await readFile(join(capture, "token"), "utf8")).trim();
    const post = (authorization, body) => fetch(`${server.url}/api/internal/hook`, {
      method: "POST", signal: AbortSignal.timeout(10_000),
      headers: { "content-type": "application/json", ...(authorization ? { authorization } : {}) },
      body: JSON.stringify(body),
    }).then(async (response) => ({ status: response.status, body: await response.json().catch(() => null) }));
    const timeout = { event: "PostToolUseFailure", payload: {
      hook_event_name: "PostToolUseFailure", tool_name: "Bash", tool_input: { command: "npm run build" },
      error: "Command timed out after 2m 0s",
    } };
    const agentsStatus = (authorization) => fetch(`${server.url}/api/internal/agents`, {
      signal: AbortSignal.timeout(10_000), headers: authorization ? { authorization } : {},
    }).then((response) => response.status);
    const identity = new Set(["ELECTRON_RUN_AS_NODE", "OMB_HARNESS_URL", "OMB_COMMS_TOKEN"]);
    const result = {
      agentsFlags: Object.fromEntries(Object.entries(agentsEnv).filter(([key]) => !identity.has(key)).map(([key, value]) => [key, key === "OMB_BOT_ID" ? (value === bot ? "bot" : value) : key === "OMB_THREAD_ID" ? (value === thread ? "thread" : value) : value]).sort()),
      agentsHarness: /^http:\/\/127\.0\.0\.1:\d+$/.test(agentsEnv.OMB_HARNESS_URL),
      agentsTokenAccepted: (await agentsStatus(`Bearer ${agentsEnv.OMB_COMMS_TOKEN}`)) !== 401,
      agentsTokenMissing: await agentsStatus(undefined),
      events: Object.keys(settings.hooks ?? {}).sort(),
      urlIsLoopback: /^http:\/\/127\.0\.0\.1:\d+$/.test(url),
      withToken: await post(`Bearer ${token}`, timeout),
      withoutToken: (await post(undefined, timeout)).status,
      forged: (await post(`Bearer ${"ab".repeat(32)}`, timeout)).status,
    };
    await writeFile(finish, "ok");
    return { result, ownServer: url === server.url, servers: Object.keys(mcp).sort() };
  };
  const [{ result: node, servers: nodeServers }, { result: rust, ownServer, servers: rustServers }] = await Promise.all(["node", "rust"].map((side) => trace(side)));
  assert.equal(ownServer, true);
  assert.deepEqual(nodeServers, ["agents", "data", "phone"]);
  assert.deepEqual(rustServers, ["agents", "phone"]);
  assert.deepEqual(node.events, ["PostToolUse", "PostToolUseFailure", "PreCompact", "SessionStart"]);
  assert.equal(node.withToken.status, 200, JSON.stringify(node));
  assert.deepEqual(rust, node);
});

test("the default build honours the desktop Companion token like pinned Node", {
  skip: process.platform === "win32", timeout: 90_000,
}, async (t) => {
  const trace = async (side) => {
    const { root, children } = await fixture(t, `omb-companion-token-${side}-`);
    const dir = join(root, "workspace");
    await mkdir(dir);
    await seedWorkspace(dir, "seed-http");
    const owner = randomBytes(32).toString("base64url");
    const token = randomBytes(32).toString("base64url");
    const server = side === "node"
      ? await startNode(children, dir, owner, token)
      : await startRust(children, dir, owner, { HOME: root, PATH: process.env.PATH }, dispatchBinary, token);
    const companion = (auth, device = "phone-1") => ({
      "x-openmausbot-companion": "1", "x-openmausbot-companion-device": device,
      ...(auth === undefined ? {} : { "x-openmausbot-companion-auth": auth }),
    });
    const read = async (headers) => {
      const { status, body } = await call(server, "GET", SNAPSHOT, undefined, headers);
      return { status, bots: status === 200 ? body.bots?.length : null };
    };
    return {
      companion: await read(companion(token)),
      wrongToken: (await read(companion("x".repeat(43)))).status,
      noToken: (await read(companion(undefined))).status,
      ownerAsCompanion: (await read(companion(owner))).status,
      badDevice: (await read(companion(token, "bad device!"))).status,
      withOrigin: (await read({ ...companion(token), origin: server.url })).status,
      tokenWithoutMarker: (await read({ "x-openmausbot-companion-auth": token })).status,
    };
  };
  const [node, rust] = await Promise.all(["node", "rust"].map((side) => trace(side)));
  assert.equal(node.companion.status, 200, JSON.stringify(node));
  const { noToken: nodeNoToken, withOrigin: nodeWithOrigin, ...nodeRest } = node;
  const { noToken: rustNoToken, withOrigin: rustWithOrigin, ...rustRest } = rust;
  assert.deepEqual(rustRest, nodeRest);
  assert.deepEqual([nodeNoToken, nodeWithOrigin], [200, 200]);
  assert.deepEqual([rustNoToken, rustWithOrigin], [403, 403]);
});

async function claudeHardKill(t, side, next) {
  const { root, children, streams } = await fixture(t, `omb-claude-orphan-${side}-`);
  const dir = join(root, "workspace");
  await mkdir(dir);
  const { bot, active: thread } = await seedWorkspace(dir, "seed-http");
  const owner = randomBytes(32).toString("base64url");
  const cli = join(root, "claude");
  const gate = join(root, "finish");
  const launches = join(root, "launches.jsonl");
  const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
  const executable = [process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(quote).join(" ");
  await writeFile(cli, [
    "#!/bin/sh",
    `export FAKE_CLAUDE_MODE=slow FAKE_CLAUDE_SLOW_FINISH_GATE=${quote(gate)} FAKE_CLAUDE_LAUNCHES=${quote(launches)}`,
    `exec ${executable} "$@"`,
    "",
  ].join("\n"), { mode: 0o700 });
  await writeFile(join(dir, "config.json"), JSON.stringify({
    instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } },
  }));
  await mkdir(join(dir, "tmp"), { recursive: true });
  const start = async (dispatch = "1") => {
    const server = side === "node"
      ? await startNode(children, dir, owner)
      : await startRust(children, dir, owner, { OMB_CLAUDE_DISPATCH: dispatch, HOME: root, PATH: process.env.PATH }, dispatchBinary);
    const stream = await openSse(server.url + "/api/events?frames=thread", { [ownerHeader]: owner, "sec-fetch-site": "same-origin" });
    streams.push(stream);
    await stream.until((frame) => frame.kind === "hello");
    return { server: { ...server, owner }, stream };
  };
  const pids = async () => (await readFile(launches, "utf8").catch(() => "")).trim().split("\n")
    .filter(Boolean).map((line) => JSON.parse(line))
    .filter(({ argv }) => argv.includes("--session-id") || argv.includes("--resume")).map(({ pid }) => pid);
  const alive = (pid) => {
    try { process.kill(pid, 0); return true; } catch { return false; }
  };
  const path = `/api/bots/${bot}/messages`;
  const history = `/api/threads/${thread}/messages?limit=40`;
  const send = (server, text) => call(server, "POST", path, { threadId: thread, text, sendId: randomUUID() });

  const first = await start();
  const sent = await send(first.server, "Before the crash.");
  assert.equal(sent.status, 202, JSON.stringify(sent.body));
  const { event: started } = await first.stream.until((frame) => frame.kind === "runtime"
    && frame.event.type === "turn.started" && frame.event.threadId === thread);
  await waitFor(async () => (await pids()).length === 1, 15_000);
  const [orphan] = await pids();
  t.after(() => { if (alive(orphan)) process.kill(orphan, "SIGKILL"); });
  // Killed only once the turn is quiet, so the crash does not also interrupt a workspace write.
  await first.stream.until((frame) => frame.kind === "runtime" && frame.event.turnId === started.turnId
    && frame.event.type === "item.completed");
  await new Promise((resolve) => setTimeout(resolve, 500));
  first.stream.close();
  await waitForExit(first.server.child, { signal: "SIGKILL" });
  assert.equal(alive(orphan), true, "the engine outlives its killed backend");

  const second = await start(next === "off" ? "0" : "1");
  // Pinned Node sweeps leftovers beside its start, Rust before it serves.
  if (side === "node") await waitFor(() => !alive(orphan), 15_000);
  else assert.equal(alive(orphan), false, "Rust ends leftovers before it serves");
  if (next === "off") return;
  if (next === "stop") {
    const stopped = await call(second.server, "POST", `/api/bots/${bot}/interrupt`, { threadId: thread });
    assert.equal(stopped.status, 200, JSON.stringify(stopped.body));
    assert.equal((await pids()).length, 1);
  }
  const followup = await send(second.server, "After the crash.");
  assert.equal(followup.status, 202, JSON.stringify(followup.body));
  await waitFor(async () => (await pids()).length === 2, 15_000);
  await writeFile(gate, "finish");
  const { event } = await second.stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === thread
    && frame.event.type === "turn.completed" && frame.event.turnId !== started.turnId);
  assert.equal(event.ok, true);
  const page = await call(second.server, "GET", history);
  const replies = page.body.messages.filter((row) => row.role === "bot" && row.kind === "text" && row.turnId === event.turnId);
  assert.ok(replies.some((row) => row.text.includes("After the crash.")), JSON.stringify(replies));
  assert.ok(!replies.some((row) => row.text.endsWith("Before the crash.")), JSON.stringify(replies));
  assert.equal((await pids()).length, 2);
}

for (const next of ["send", "stop"]) {
  test(`Claude ends the engine a crashed backend left, like pinned Node, then takes a ${next}`, {
    skip: process.platform === "win32", timeout: 60_000,
  }, async (t) => {
    await claudeHardKill(t, "rust", next);
    await claudeHardKill(t, "node", next);
  });
}

test("Claude ends the engine a crashed backend left when the dispatch switch is off", {
  skip: process.platform === "win32", timeout: 60_000,
}, async (t) => {
  await claudeHardKill(t, "rust", "off");
});

test("Claude Stop reports the cost pinned Node reports", {
  skip: process.platform === "win32", timeout: 90_000,
}, async (t) => {
  const node = await claudeApprovalTrace(t, "node");
  const rust = await claudeApprovalTrace(t, "rust");
  assert.equal(node.stop.completed.cost, 0);
  assert.equal(rust.stop.completed.cost, node.stop.completed.cost);
});

test("Claude Ask-mode permission cards match pinned Node", {
  skip: process.platform === "win32", timeout: 90_000,
}, async (t) => {
  const node = await claudeApprovalTrace(t, "node");
  const rust = await claudeApprovalTrace(t, "rust");
  assert.equal(node.asks[0].answer.behavior, "allow");
  assert.ok(node.asks[0].answer.updatedPermissions?.length, JSON.stringify(node.asks[0].answer));
  assert.equal(node.asks[1].answer.behavior, "deny");
  assert.equal(node.asks[0].card.card.commandAllowlist?.command, "echo fixture approval");
  // The two sides run in separate folders.
  for (const [side, trace] of [["node", node], ["rust", rust]]) {
    for (const { card, settled } of trace.asks) {
      for (const scope of [card.card.commandAllowlist, settled.card.commandAllowlist].filter(Boolean)) {
        assert.match(scope.cwd, new RegExp(`omb-claude-ask-${side}-[^/]+/workspace/`));
        scope.cwd = scope.cwd.replace(/^.*?\/workspace\//, "<workspace>/").replace(/[0-9a-f-]{36}/g, "<id>");
      }
    }
  }
  assert.deepEqual(rust, node);
});

async function prepareStoredAvatar({ dir }) {
  await mkdir(join(dir, "attachments"), { recursive: true });
  await writeFile(join(dir, "attachments", "profile-avatar.png"), Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+j2ioAAAAASUVORK5CYII=", "base64"));
}

async function botProfileTrace(t, side, format) {
  const rig = await claudeAskRig(t, side, {
    seedMode: format === 2 ? "seed-history-inline" : "seed-http",
    prepare: prepareStoredAvatar,
  });
  const { api, dir, bot, stream } = rig;
  const fields = ["name", "title", "description", "soul", "soulHash", "soulDrift", "notifications", "avatarUrl", "avatarCrop", "avatarZoom", "avatarFocusX", "avatarFocusY", "mascotBody", "mascotFaceColor", "mascotBodyColor", "mascotMaterial", "voice", "voicePlaybackRate", "speakReplies", "replyStyle"];
  const pick = (row) => Object.fromEntries(fields.filter((key) => Object.hasOwn(row, key)).map((key) => [key, row[key]]));
  const trace = [];
  const path = `/api/bots/${bot}/profile`;
  const fakeSensitiveSoul = "Use sk-ant-api03-SECRETSECRETSECRETSECRET privately.";
  for (const patch of [
    { avatarUrl: "/api/attachments/profile-avatar.png", mascotBody: "obj-camera", name: "Parity profile", title: "New title", description: "Two\nlines.", soul: "Keep the fixture exact.", notifications: false, avatarCrop: "square", avatarZoom: 2, avatarFocusX: 0.3, avatarFocusY: 0.8, mascotFaceColor: "black", mascotBodyColor: "#123abc", mascotMaterial: "matte", voice: "fixture-voice", voicePlaybackRate: 1.25, speakReplies: true, replyStyle: "conversational" },
    { soul: "", notifications: true, avatarUrl: null, voicePlaybackRate: null, mascotFaceColor: null, mascotBodyColor: null, mascotMaterial: null, speakReplies: false },
    { soul: fakeSensitiveSoul },
    { soul: "" },
    { soul: "Keep «redacted note» as literal documentation." },
    { soul: "" },
    { description: "First\uFEFFsecond\u0085last" },
  ]) {
    const response = await call(api, "PATCH", path, patch);
    assert.equal(response.status, 200, JSON.stringify(response));
    const frame = await stream.until((frame) => frame.kind === "bot" && frame.bot.id === bot && Object.entries(patch).every(([key, value]) => key === "voicePlaybackRate" && value === null ? !frame.bot[key] : key === "avatarUrl" && value === null ? !frame.bot[key] : frame.bot[key] === value));
    assert.deepEqual(pick(frame.bot), pick(response.body.bot));
    const snapshot = (await call(api, "GET", SNAPSHOT)).body.bots.find((row) => row.id === bot);
    assert.deepEqual(pick(snapshot), pick(response.body.bot));
    trace.push(pick(response.body.bot));
  }
  const latestProfile = trace.at(-1);
  for (const patch of [{ name: "" }, { title: "two\nlines" }, { notifications: 1 }, { soul: "x".repeat(24001) }, { name: "x".repeat(101) }, { name: "ok", unknown: true }, { avatarZoom: 0 }, { mascotMaterial: "glass" }, { voicePlaybackRate: 3 }, { avatarUrl: "/api/attachments/missing.png" },
    null, [], false, 23, "\"literal\"", "{", { name: null }, { title: false }, { description: 4 }, { soul: [] }, { voice: {} },
    { description: "x".repeat(4001) }, { voice: "x".repeat(201) }, { avatarCrop: null }, { avatarCrop: "bad" },
    { avatarZoom: 4 }, { avatarZoom: "1" }, { avatarFocusX: -1 }, { avatarFocusY: 2 }, { avatarFocusX: false },
    { mascotBody: "bad" }, { mascotBody: null }, { mascotFaceColor: 2 }, { mascotBodyColor: "#bad" },
    { mascotMaterial: 2 }, { voicePlaybackRate: "1" }, { speakReplies: null }, { replyStyle: "brief" },
  ]) {
    const response = await call(api, "PATCH", path, patch);
    assert.equal(response.status, 400, JSON.stringify(response));
    trace.push(response);
  }
  const forbidden = await call({ ...api, owner: "wrong-fixture-owner" }, "PATCH", path, { name: "Forbidden" });
  assert.equal(forbidden.status, 403);
  trace.push(forbidden);
  const missing = await call(api, "PATCH", "/api/bots/missing-bot/profile", { name: "Missing" });
  assert.equal(missing.status, 404);
  trace.push(missing);
  await waitForExit(api.child, { signal: "SIGTERM", graceMs: 10_000 });
  const disk = JSON.parse(await readFile(join(dir, "bots.json"), "utf8")).find((row) => row.id === bot);
  trace.push(pick(disk));
  assert.equal(await readFile(join(dir, "bots", bot, "SOUL.md"), "utf8"), "");
  const history = (await readFile(join(dir, "bots", bot, "history.ndjson"), "utf8")).trim().split("\n").map(JSON.parse);
  assert.ok(history.some((row) => row.field === "soul" && row.before === "Keep the fixture exact." && row.after === "" && row.canRestore));
  assert.ok(!JSON.stringify(history).includes(fakeSensitiveSoul));
  assert.ok(history.some((row) => row.field === "soul" && row.canRestore === false && row.restoreUnavailableReason));
  trace.push(history.map(({ id: _id, at: _at, ...row }) => row));
  const restarted = side === "node" ? await startNode(rig.children, dir, api.owner)
    : await startRust(rig.children, dir, api.owner, { HOME: rig.root, PATH: process.env.PATH, OMB_CLAUDE_DISPATCH: "1" }, dispatchBinary);
  const restartedProfile = pick((await call({ ...restarted, owner: api.owner }, "GET", SNAPSHOT)).body.bots.find((row) => row.id === bot));
  assert.deepEqual(restartedProfile, latestProfile);
  trace.push(restartedProfile);
  await waitForExit(restarted.child, { signal: "SIGTERM", graceMs: 10_000 });
  const reopened = await startNode(rig.children, dir, api.owner);
  trace.push(pick((await call({ ...reopened, owner: api.owner }, "GET", SNAPSHOT)).body.bots.find((row) => row.id === bot)));
  return trace;
}

for (const format of [3, 2]) {
  test(`bot profile edits, validation, live frames and Node reopen on format ${format} match pinned Node`, { timeout: 180_000 }, async (t) => {
    const node = await botProfileTrace(t, "node", format);
    assert.deepEqual(await botProfileTrace(t, "rust", format), node);
  });
}

async function botDeletionTrace(t, format, dispatch) {
  const traces = [];
  for (const side of ["node", "rust"]) {
    let target;
    let group;
    const rig = await claudeAskRig(t, side, {
      dispatch,
      prepare: async ({ dir, children, owner, bot: starter }) => {
        const seed = await startNode(children, dir, owner);
        try {
          const created = await call({ ...seed, owner }, "POST", "/api/bots", { name: "Deletion fixture", color: "blue", modelSelection: { instanceId: "claude", model: "claude-sonnet-5" } });
          assert.equal(created.status, 201, JSON.stringify(created.body));
          target = created.body.bot;
          const permission = await call({ ...seed, owner }, "PATCH", `/api/bots/${target.id}`, {approvalMode: "ask", autoApprove: false, applyToAllThreads: true});
          assert.equal(permission.status, 200, JSON.stringify(permission));
          const channel = await call({ ...seed, owner }, "POST", "/api/groups", { name: "Deletion channel", memberIds: [target.id, starter], defaultResponder: { kind: "member", botId: target.id } });
          assert.equal(channel.status, 201, JSON.stringify(channel.body));
          group = channel.body.group;
        } finally { await waitForExit(seed.child, { signal: "SIGTERM", graceMs: 10_000 }); }
        if (format === 2) {
          const database = new DatabaseSync(join(dir, "registry.db"), { readOnly: true });
          try {
            for (const [file, kind] of [["bots.json", "bot"], ["groups.json", "group"]]) {
              const records = JSON.parse(await readFile(join(dir, file), "utf8"));
              for (const record of records) {
                if (!record.threadsIn) continue;
                record.tasks = database.prepare("SELECT record FROM threads WHERE owner_kind = ? AND owner_id = ? AND deleted_at IS NULL ORDER BY seq").all(kind, record.id).map((row) => JSON.parse(row.record));
                delete record.threadsIn;
              }
              await writeFile(join(dir, file), JSON.stringify(records));
            }
          } finally { database.close(); }
          for (const name of ["registry.db", "registry.db-wal", "registry.db-shm", "registry.generation"]) await rm(join(dir, name), { force: true });
          await writeFile(join(dir, "data-format.json"), JSON.stringify({format: 2}));
        }
        const { id: bot, threadId: thread } = target;
        for (const path of [`workspaces/${bot}/memory/fixture.md`, `skill-state/${bot}/skills.json`, `events/${thread}.ndjson`, `native/${thread}.ndjson`]) {
          await mkdir(dirname(join(dir, path)), { recursive: true });
          await writeFile(join(dir, path), path.endsWith("skills.json") ? "{}\n" : "fixture deletion marker\n");
        }
        await writeFile(join(dir, "unrelated-fixture-marker"), "keep\n");
      },
    });
    const { api, dir, stream } = rig;
    const { id: bot, threadId: thread } = target;
    const before = (await call(api, "GET", "/api/bots")).body.bots.find((row) => row.id === bot);
    const threads = [...new Set([before.threadId, ...before.tasks.map((task) => task.threadId)])];
    if (dispatch) {
      const running = await call(api, "POST", `/api/bots/${bot}/messages`, {threadId: thread, text: "Active deletion fixture", sendId: randomUUID()});
      assert.equal(running.status, 202, JSON.stringify(running));
      await rig.turnLaunch(new Set()).catch(async (cause) => {
        const page = await call(api, "GET", `/api/bots/${bot}/messages?threadId=${thread}`);
        throw new Error(JSON.stringify({side, page}), {cause});
      });
      await waitFor(() => existsSync(join(rig.root, "dump.json")), 10_000);
      const queued = await call(api, "POST", `/api/bots/${bot}/messages`, {threadId: thread, text: "Queued deletion fixture", followUp: "queue", sendId: randomUUID()});
      assert.equal(queued.status, 202, JSON.stringify(queued));
      assert.equal(queued.body.queued, true);
    }
    const defaultRefusal = await call(api, "DELETE", `/api/bots/${rig.bot}`);
    assert.equal(defaultRefusal.status, 409);
    const start = stream.frames.length;
    const deleted = await call(api, "DELETE", `/api/bots/${bot}`);
    assert.equal(deleted.status, 200, JSON.stringify({side, deleted}));
    if (deleted.status === 200) await stream.until((frame) => frame.kind === "bot.deleted" && frame.botId === bot);
    const missing = await call(api, "DELETE", `/api/bots/${bot}`);
    const frames = stream.frames.slice(start).filter((frame) => ["bot.deleted", "thread.deleted"].includes(frame.kind)).map((frame) => ({ kind: frame.kind, bot: frame.botId === bot, thread: threads.indexOf(frame.threadId) }));
    const snapshotResponse = await call(api, "GET", "/api/bots");
    assert.equal(snapshotResponse.status, 200, JSON.stringify({side, snapshotResponse}));
    const snapshotBody = snapshotResponse.body;
    const snapshot = snapshotBody.bots.some((row) => row.id === bot);
    const channel = snapshotBody.groups.find((row) => row.id === group.id);
    const groupState = { hasBot: channel.memberIds.includes(bot), responders: channel.defaultResponder?.kind, responderRemoved: channel.defaultResponder?.botId === bot };
    stream.close();
    await waitForExit(api.child, { signal: "SIGTERM", graceMs: 10_000 });
    const saved = JSON.parse(await readFile(join(dir, "bots.json"), "utf8")).some((row) => row.id === bot);
    const savedChannel = JSON.parse(await readFile(join(dir, "groups.json"), "utf8")).find((row) => row.id === group.id);
    const savedGroupState = {hasBot: savedChannel.memberIds.includes(bot), responderRemoved: savedChannel.defaultResponder?.botId === bot};
    const database = new DatabaseSync(join(dir, "messages.db"), { readOnly: true });
    let messages;
    let queueRows;
    try {
      messages = threads.map((id) => database.prepare("SELECT COUNT(*) AS n FROM messages WHERE thread_id = ?").get(id).n);
      queueRows = threads.map((id) => database.prepare("SELECT COUNT(*) AS n FROM chat_followups WHERE thread_id = ?").get(id).n);
    }
    finally { database.close(); }
    const paths = [`workspaces/${bot}`, `skill-state/${bot}`, `events/${thread}.ndjson`, `native/${thread}.ndjson`].map((path) => existsSync(join(dir, path)));
    let tombstones = [];
    if (existsSync(join(dir, "registry.db"))) {
      const registry = new DatabaseSync(join(dir, "registry.db"), { readOnly: true });
      try { tombstones = registry.prepare("SELECT kind FROM tombstones WHERE id = ?").all(bot); }
      finally { registry.close(); }
    }
    assert.equal(await readFile(join(dir, "unrelated-fixture-marker"), "utf8"), "keep\n");
    const reopenOwner = randomBytes(32).toString("base64url");
    const reopened = await startNode([], dir, reopenOwner);
    let reopenedHasBot;
    try { reopenedHasBot = (await call({ ...reopened, owner: reopenOwner }, "GET", "/api/bots")).body.bots?.some((row) => row.id === bot); }
    finally { await waitForExit(reopened.child, { signal: "SIGTERM", graceMs: 10_000 }); }
    traces.push({ defaultRefusal, deleted, missing, frames, snapshot, saved, messages, paths, tombstones, reopenedHasBot, groupState, savedGroupState, queueRows });
  }
  return traces;
}

for (const format of [2, 3]) for (const dispatch of [true, false]) {
  test(`deleting a bot on format ${format} with dispatch ${dispatch ? "on" : "off"} removes its owned data and survives Node reopen like pinned Node`, {
    skip: process.platform === "win32", timeout: 180_000,
    todo: dispatch && "Pinned Node recreates the deleted turn journals when its retained CLI closes",
  }, async (t) => {
    const traces = await botDeletionTrace(t, format, dispatch);
    assert.equal(traces[0].deleted.status, 200);
    assert.deepEqual(traces[1], traces[0]);
  });
}

for (const format of [2, 3]) test(`deleting an active bot settles Stop and removes queued messages like pinned Node, format ${format}`, {
  skip: process.platform === "win32", timeout: 180_000,
}, async (t) => {
  const [node, rust] = await botDeletionTrace(t, format, true);
  assert.deepEqual(rust.deleted, node.deleted);
  assert.deepEqual(rust.missing, node.missing);
  assert.deepEqual(rust.frames, node.frames);
  assert.deepEqual(rust.messages, node.messages);
  assert.deepEqual(rust.queueRows, node.queueRows);
  assert.deepEqual(rust.tombstones, node.tombstones);
  assert.deepEqual(rust.groupState, node.groupState);
  assert.deepEqual(rust.savedGroupState, node.savedGroupState);
  assert.deepEqual(rust.snapshot, node.snapshot);
  assert.deepEqual(rust.reopenedHasBot, node.reopenedHasBot);
  // The bot's folders as Node's; its turn journals are gone, where pinned Node writes them again as the CLI it kept closes.
  assert.deepEqual(rust.paths.slice(0, 2), node.paths.slice(0, 2));
  assert.deepEqual(rust.paths.slice(2), [false, false]);
});

test("Claude writes redacted canonical and native turn journals like pinned Node", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const traces = [];
  const raw = "token=fixture-native-journal-secret";
  for (const side of ["node", "rust"]) {
    const rig = await claudeAskRig(t, side, {env: {FAKE_CLAUDE_REPLIES: () => JSON.stringify([raw])}});
    const {api, bot, thread, stream, dir, finish} = rig;
    const sent = await call(api, "POST", `/api/bots/${bot}/messages`, {threadId: thread, text: "Journal fixture", sendId: randomUUID()});
    assert.equal(sent.status, 202);
    await rig.turnLaunch(new Set());
    await writeFile(finish, "finish");
    await stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === thread && frame.event.type === "turn.completed");
    stream.close();
    await waitForExit(api.child, {signal: "SIGTERM", graceMs: 10_000});
    const rows = {};
    for (const folder of ["events", "native"]) {
      const file = join(dir, folder, `${thread}.ndjson`);
      assert.equal(existsSync(file), true, `${side} ${folder} journal exists`);
      const text = await readFile(file, "utf8");
      assert.equal(text.includes(raw), false, `${side} ${folder} journal redacts credential-shaped text`);
      rows[folder] = text.trim().split("\n").map(JSON.parse);
    }
    const needed = ["turn.started", "session.started", "turn.completed"];
    const canonical = rows.events.filter((row) => needed.includes(row.type)).map(({type, provider}) => ({type, provider}));
    const native = rows.native.filter((row) => row.source === "claude.sdk.message" && ["user", "system", "assistant", "result"].includes(row.msg?.type))
      .map(({dir, source, msg}) => ({dir, source, type: msg.type, subtype: msg.subtype}));
    assert.deepEqual(canonical.map(({type}) => type), needed);
    assert.ok(native.some((row) => row.dir === "in" && row.type === "assistant"));
    traces.push({canonical, native});
  }
  assert.deepEqual(traces[1], traces[0]);
});

async function botCreationTrace(t, side, format, smartSetupChoices = true, dispatch = true) {
  const model = { instanceId: "claude", model: "claude-opus-5", effort: "high" };
  const defaults = { name: "Default Clerk", color: "purple", mascotBody: "circle", approvalMode: "ask", browser: false,
    composio: false, mcpServers: [], modelSelection: model, avatarUrl: "/api/attachments/profile-avatar.png" };
  const rig = await claudeAskRig(t, side, {
    dispatch,
    prepare: prepareStoredAvatar,
    seedMode: format === 2 ? "seed-history-inline" : "seed-http",
    config: { defaultModelSelection: model, newBotDefaults: { profile: defaults }, features: { smartSetupChoices } },
  });
  const { api, dir, stream, children } = rig;
  const trace = [];
  for (const body of [null, [], false, { useDefaults: "yes" }, { settings: null }, { settings: { unknown: true } },
    { name: "x".repeat(101) }, { title: "two\nlines" }, { section: 3 }, { section: "x".repeat(61) },
    { settings: { avatarUrl: "/api/attachments/missing.png" } }]) {
    const response = await call(api, "POST", "/api/bots", body);
    assert.equal(response.status, 400, JSON.stringify(response));
    trace.push(response);
  }
  const denied = await call({ ...api, owner: "wrong-fixture-owner" }, "POST", "/api/bots", {});
  assert.equal(denied.status, 403);
  trace.push(denied);
  const ids = new Map();
  const normalized = (value, key) => {
    if (ids.has(value)) return ids.get(value);
    if (typeof value === "number" && ["at", "createdAt", "updatedAt", "lastThreadOrderAt"].includes(key)) return 0;
    if (Array.isArray(value)) return value.map((item) => normalized(item));
    if (!value || typeof value !== "object") return value;
    return Object.fromEntries(Object.entries(value).filter(([field]) => field !== "cursor").map(([field, item]) => [field, normalized(item, field)]));
  };
  const created = [];
  let priorSequence = 0;
  for (const body of [
    {},
    { name: "Named Clerk", title: "Exact title", description: "Keeps the fixture exact.", settings: { soul: "Use the pinned reference." } },
    { name: "Top-level Name", settings: { name: "Nested Name", notifications: false, speakReplies: true }, section: "Research" },
    { useDefaults: false, name: "Without Defaults", modelSelection: model,
      settings: { color: "blue", mascotBody: "circle", approvalMode: "ask", browser: false, composio: false, mcpServers: [], soul: "Explicit settings." } },
  ]) {
    const response = await call(api, "POST", "/api/bots", body);
    assert.equal(response.status, 201, JSON.stringify(response));
    const bot = response.body.bot;
    const ordinal = created.length;
    ids.set(bot.id, `<bot-${ordinal}>`);
    ids.set(bot.threadId, `<thread-${ordinal}>`);
    assert.equal(bot.tasks.length, 1);
    assert.equal(bot.tasks[0].threadId, bot.threadId);
    assert.equal(bot.messages.length, 1);
    ids.set(bot.messages[0].id, `<greeting-${ordinal}>`);
    assert.equal(bot.activeLeafId, bot.messages[0].id);
    assert.equal(bot.messages[0].role, "bot");
    assert.equal(bot.messages[0].kind, "text");
    assert.equal(bot.messages[0].text, `Hi, I'm ${bot.name}. What would you like me to do?`);
    const frame = await stream.until((frame) => frame.kind === "bot" && frame.bot.id === bot.id);
    const greeting = await stream.until((frame) => frame.kind === "message" && frame.message.id === bot.messages[0].id);
    const snapshot = (await call(api, "GET", SNAPSHOT)).body.bots.find((row) => row.id === bot.id);
    assert.equal(snapshot.name, bot.name);
    assert.equal(await readFile(join(dir, "bots", bot.id, "SOUL.md"), "utf8"), bot.soul);
    const search = await call(api, "GET", `/api/search?${new URLSearchParams({ q: bot.name, threadId: bot.threadId })}`);
    assert.equal(search.status, 200, JSON.stringify(search));
    assert.equal(search.body.hits.length, 1, JSON.stringify(search));
    assert.equal(search.body.hits[0].messageId, bot.messages[0].id);
    assert.equal(search.body.hits[0].botId, bot.id);
    assert.equal(search.body.hits[0].onActivePath, true);
    trace.push(normalized(search));
    created.push(bot.id);
    if (smartSetupChoices) {
      trace.push(normalized({ response, frame, greeting, snapshot }));
    } else {
      const { seq: botSequence, ...botFrame } = frame;
      const { seq: greetingSequence, ...greetingFrame } = greeting;
      assert.ok(Number.isSafeInteger(botSequence) && Number.isSafeInteger(greetingSequence));
      assert.ok(priorSequence < botSequence && botSequence < greetingSequence);
      priorSequence = greetingSequence;
      trace.push(normalized({ response, frame: botFrame, greeting: greetingFrame, snapshot }));
    }
  }
  await waitForExit(api.child, { signal: "SIGTERM", graceMs: 10_000 });
  const disk = JSON.parse(await readFile(join(dir, "bots.json"), "utf8")).filter((row) => created.includes(row.id));
  assert.equal(disk.length, created.length);
  trace.push(normalized(disk));
  const restarted = side === "node" ? await startNode(children, dir, api.owner)
    : await startRust(children, dir, api.owner, { HOME: rig.root, PATH: process.env.PATH, OMB_CLAUDE_DISPATCH: dispatch ? "1" : "0" }, dispatchBinary);
  trace.push(normalized((await call({ ...restarted, owner: api.owner }, "GET", SNAPSHOT)).body.bots.filter((row) => created.includes(row.id))));
  await waitForExit(restarted.child, { signal: "SIGTERM", graceMs: 10_000 });
  const reopened = await startNode(children, dir, api.owner);
  trace.push(normalized((await call({ ...reopened, owner: api.owner }, "GET", SNAPSHOT)).body.bots.filter((row) => created.includes(row.id))));
  return trace;
}

for (const format of [3, 2]) {
  test(`bot creation defaults, validation, greeting and Node reopen on format ${format} match pinned Node`, {
    timeout: 180_000,
    skip: process.env.OMB_RUN_CREATION_SMART_SETUP_GAP !== "1",
  }, async (t) => {
    const node = await botCreationTrace(t, "node", format);
    assert.deepEqual(await botCreationTrace(t, "rust", format), node);
  });
}

for (const format of [3, 2]) {
  test(`bot creation without smart setup persists defaults and greeting on format ${format}`, { timeout: 180_000 }, async (t) => {
    const node = await botCreationTrace(t, "node", format, false);
    assert.deepEqual(await botCreationTrace(t, "rust", format, false), node);
  });
}

test("bot creation without smart setup works on format 2 with dispatch off", { timeout: 180_000 }, async (t) => {
  const node = await botCreationTrace(t, "node", 2, false, false);
  assert.deepEqual(await botCreationTrace(t, "rust", 2, false, false), node);
});

for (const format of [3, 2]) {
  test(`bot creation refuses unported smart setup before persisting a bot on format ${format}`, { timeout: 60_000 }, async (t) => {
    const { api, dir } = await claudeAskRig(t, "rust", {
      seedMode: format === 2 ? "seed-history-inline" : "seed-http",
      config: { newBotDefaults: { profile: {
        name: "Smart Setup Clerk", color: "purple", mascotBody: "circle", approvalMode: "ask",
        modelSelection: { instanceId: "claude", model: "claude-opus-5", effort: "high" },
      } } },
    });
    const rosterPath = join(dir, "bots.json");
    const before = await readFile(rosterPath);
    const response = await call(api, "POST", "/api/bots", {});
    assert.deepEqual(response, { status: 501, body: { error: "smart setup suggestions are not available" } });
    assert.deepEqual(await readFile(rosterPath), before);
  });
}

async function botCreationApprovalRefusals(t, side, format) {
  const rig = await claudeAskRig(t, side, {
    dispatch: false,
    seedMode: format === 2 ? "seed-history-inline" : "seed-http",
    config: { newBotDefaults: { profile: { approvalMode: "custom" } } },
  });
  const { api, dir } = rig;
  const rosterPath = join(dir, "bots.json");
  const before = await readFile(rosterPath);
  const trace = [];
  for (const [body, status] of [
    [{}, 403],
    [{ useDefaults: false, settings: { approvalMode: "custom" } }, 403],
    [{ useDefaults: false, settings: { approvalMode: "invalid" } }, 400],
    [{ useDefaults: false, settings: { approvalMode: null } }, 400],
  ]) {
    const response = await call(api, "POST", "/api/bots", body);
    assert.equal(response.status, status, JSON.stringify(response));
    assert.deepEqual(await readFile(rosterPath), before);
    trace.push(response);
  }
  return trace;
}

for (const format of [3, 2]) {
  test(`bot creation refuses invalid approval settings like pinned Node on format ${format}`, { timeout: 60_000 }, async (t) => {
    const node = await botCreationApprovalRefusals(t, "node", format);
    assert.deepEqual(await botCreationApprovalRefusals(t, "rust", format), node);
  });
}

test("desktop notifications retain fractional timestamps like pinned Node", { timeout: 45_000 }, async (t) => {
  const { root, children } = await fixture(t, "omb-notification-time-");
  const nodeDir = await mkdtemp(join(root, "node-"));
  const rustDir = join(root, "rust");
  await seed(nodeDir);
  const cutoff = 1_700_000_000_003.5;
  const db = new DatabaseSync(join(nodeDir, "messages.db"));
  try {
    const setAt = db.prepare("UPDATE notification_log SET at = ? WHERE id = ?");
    assert.equal(setAt.run(cutoff - 0.25, "note-unread-a").changes, 1);
    assert.equal(setAt.run(cutoff, "note-unread-b").changes, 1);
    db.exec("PRAGMA wal_checkpoint(TRUNCATE)");
  } finally {
    db.close();
  }
  await copyWorkspace(nodeDir, rustDir);
  const owner = randomBytes(32).toString("base64url");
  const node = { ...await startNode(children, nodeDir, owner), owner };
  const feed = (server) => call(server, "GET", "/api/notifications");
  const clear = (server) => call(server, "POST", `/api/notifications/clear?before=${cutoff}`, {});
  const before = await feed(node);
  assert.equal(before.status, 200);
  assert.deepEqual(before.body.notifications.filter(({ id }) => id.startsWith("note-unread-")).map(({ id, at }) => [id, at]), [
    ["note-unread-b", cutoff], ["note-unread-a", cutoff - 0.25],
  ]);
  const cleared = await clear(node);
  assert.deepEqual(cleared, { status: 200, body: { ok: true } });
  const after = await feed(node);
  assert.equal(after.status, 200);
  assert.deepEqual(after.body.notifications, before.body.notifications.filter(({ at }) => at >= cutoff));

  const rust = { ...await startRust(children, rustDir, owner), owner };
  assert.deepEqual(await feed(rust), before);
  assert.deepEqual(await clear(rust), cleared);
  assert.deepEqual(await feed(rust), after);
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const reopened = { ...await startNode(children, rustDir, owner), owner };
  assert.deepEqual(await feed(reopened), after);
});

test("desktop notification IDs use the same literal URL grammar as pinned Node", { timeout: 45_000 }, async (t) => {
  const { root, children } = await fixture(t, "omb-notification-id-");
  const nodeDir = await mkdtemp(join(root, "node-"));
  const rustDir = join(root, "rust");
  await seed(nodeDir);
  await copyWorkspace(nodeDir, rustDir);
  const owner = randomBytes(32).toString("base64url");
  const trace = async (server) => {
    const read = (id) => call(server, "POST", `/api/notifications/${id}/read`, {});
    const feed = () => call(server, "GET", "/api/notifications");
    const malformed = await Promise.all(["note%2Dheld", "%FF", "note.held"].map(read));
    const missing = await read("note-missing");
    const before = await feed();
    const valid = await read("note-held");
    const after = await feed();
    return { malformed, missing, before, valid, after };
  };
  const node = { ...await startNode(children, nodeDir, owner), owner };
  const expected = await trace(node);
  assert.deepEqual(expected.malformed.map(({ status }) => status), [404, 404, 404]);
  assert.equal(expected.missing.body.errorKey, "serverError.notification.missing");
  assert.equal(expected.before.body.notifications.find(({ id }) => id === "note-held").read, false);
  assert.deepEqual(expected.valid, { status: 200, body: { ok: true } });
  assert.equal(expected.after.body.notifications.find(({ id }) => id === "note-held").read, true);

  const rust = { ...await startRust(children, rustDir, owner), owner };
  assert.deepEqual(await trace(rust), expected);
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const reopened = { ...await startNode(children, rustDir, owner), owner };
  assert.deepEqual(await call(reopened, "GET", "/api/notifications"), expected.after);
});
