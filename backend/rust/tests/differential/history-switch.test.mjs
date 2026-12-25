import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { copyFileSync, rmSync, writeFileSync } from "node:fs";
import { mkdtemp, readFile, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { isDeepStrictEqual, promisify } from "node:util";
import { copyVerificationWorkspace, launchVerificationServer, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
const run = promisify(execFile);
const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
const TIME_KEYS = new Set(["at", "createdAt", "updatedAt", "startedAt", "lastActivityAt", "lastMessageAt", "turnStartedAt", "turnCompletedAt", "durationMs"]);
const ID_KEYS = new Set(["id", "parentId", "activeLeafId", "requestMessageId", "turnId", "messageId", "requestId", "eventId", "replyToId", "itemId"]);
const SEEDED_ID = /^(seed-line-|alternate-)/;
const differences = (node, rust, path = "") => {
  if (isDeepStrictEqual(node, rust)) return [];
  if (node && rust && typeof node === "object" && typeof rust === "object" && Array.isArray(node) === Array.isArray(rust)) {
    return [...new Set([...Object.keys(node), ...Object.keys(rust)])].flatMap((key) => differences(node[key], rust[key], `${path}.${key}`));
  }
  return [`${path || "."}: node ${JSON.stringify(node)} rust ${JSON.stringify(rust)}`];
};

async function request(origin, path, { method = "GET", headers = {}, body } = {}) {
  const response = await fetch(origin + path, {
    method, headers, ...(body === undefined ? {} : { body }), signal: AbortSignal.timeout(20_000), redirect: "manual",
  });
  const text = await response.text();
  let parsed;
  try { parsed = text ? JSON.parse(text) : null; } catch { parsed = text; }
  return { status: response.status, body: parsed };
}

async function seed(root, format) {
  const env = { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH };
  const { stdout } = await run(process.execPath, [
    upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, format === 2 ? "seed-history-inline" : "seed-history", randomUUID(),
  ], { env, timeout: 30_000 });
  return JSON.parse(stdout.trim().split("\n").at(-1));
}

async function rig(t, { format, hold, asks }) {
  const root = await mkdtemp(join(tmpdir(), "omb-switch-"));
  const tools = await mkdtemp(join(tmpdir(), "omb-switch-cli-"));
  const live = {};
  t.after(async () => {
    if (live.rust) { await waitForExit(live.rust.child, { signal: "SIGTERM" }); live.rust.lines.close(); }
    if (live.node) await live.node.close();
    await removeTempDir(tools);
    await removeTempDir(root);
  });
  const seeded = await seed(root, format);
  await writeFile(join(root, "environment-id"), randomUUID());
  const cli = join(tools, "fake-claude");
  await writeFile(cli, [
    "#!/bin/sh",
    "export FAKE_CLAUDE_TOOL_CALLS='[]'",
    ...(hold ? [`export FAKE_CLAUDE_MODE=hang FAKE_CLAUDE_RELEASE=${quote(hold)}`] : ["export FAKE_CLAUDE_MODE=happy"]),
    ...(asks ? [`export FAKE_CLAUDE_PERMISSION_ASKS=${quote(JSON.stringify(asks))}`] : []),
    `export FAKE_CLAUDE_LAUNCHES=${quote(join(tools, "launches.jsonl"))}`,
    `exec ${quote(process.execPath)} ${quote(upstreamPath("server/testing/fake-claude-cli.ts"))} "$@"`,
    "",
  ].join("\n"), { mode: 0o700 });
  await writeFile(join(root, "config.json"), JSON.stringify({ instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } } }));
  const owner = randomBytes(32).toString("base64url");
  const node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0" },
    undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (config, copy) => {
      config.instances.claude.config.cli = cli;
      config.instances.claude.config.tools = [];
      copyVerificationWorkspace(root, copy);
      copyFileSync(join(root, "environment-id"), join(copy, "environment-id"));
    }, { starter: seeded.bot, members: [seeded.bot] });
  live.node = { url: node.info.url, dir: node.info.dataDir, close: () => node.close() };
  const child = spawn(binary, [], {
    stdio: ["pipe", "pipe", "inherit"],
    env: { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1", HOME: root, PATH: process.env.PATH, OMB_CLAUDE_DISPATCH: "1" },
  });
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  const lines = createInterface({ input: child.stdout });
  const [line] = await once(lines, "line", { signal: AbortSignal.timeout(15_000) });
  assert.match(line, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  live.rust = { child, lines, url: line.split(" ").at(-1), dir: root };
  const launched = (count) => waitFor(async () => {
    const rows = (await readFile(join(tools, "launches.jsonl"), "utf8").catch(() => "")).trim().split("\n").filter(Boolean).map(JSON.parse);
    return rows.filter(({ argv }) => argv.includes("stream-json") && !argv.includes("--no-session-persistence")).length >= count;
  }, 20_000);
  return { ...makeSides(owner, seeded, live), launched };
}

function makeSides(owner, seeded, live) {
  const sides = [live.node, live.rust];
  const names = [new Map(), new Map()];
  const name = (side, id) => {
    if (typeof id !== "string" || SEEDED_ID.test(id) || Object.values(seeded).includes(id)) return id;
    if (!names[side].has(id)) names[side].set(id, `<id ${names[side].size}>`);
    return names[side].get(id);
  };
  const canonical = (side, value) => JSON.parse(JSON.stringify(value, (key, inner) => {
    if (ID_KEYS.has(key)) return name(side, inner);
    if (TIME_KEYS.has(key) && typeof inner === "number") return "<ms>";
    return inner;
  }));
  const headers = (index, extra = {}) => ({ origin: sides[index].url, [ownerHeader]: owner, ...extra });
  const one = (index, method, path, body) => request(sides[index].url, path, {
    method, headers: headers(index, body === undefined ? {} : { "content-type": "application/json" }),
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });
  const divergences = [];
  const both = async (method, path, body) => {
    const bodyFor = (index) => typeof body === "function" ? body(index) : body;
    const [node, rust] = await Promise.all([0, 1].map((index) => one(index, method, path, bodyFor(index))));
    const answer = { node: canonical(0, node), rust: canonical(1, rust), raw: { node, rust }, label: `${method} ${path}` };
    if (!isDeepStrictEqual(answer.rust, answer.node)) {
      divergences.push(`${answer.label}\n    ${differences(answer.node, answer.rust).join("\n    ")}`);
    }
    return answer;
  };
  const noDivergence = () => {
    const found = divergences.splice(0);
    assert.equal(found.length, 0, `${found.length} answers differ from pinned Node:\n${found.join("\n")}`);
  };
  const busy = (want) => Promise.all([0, 1].map((index) => waitFor(async () =>
    (await one(index, "GET", `/api/bots/${seeded.bot}?messages=0`)).body.bot.busy === want, 20_000)));
  const rows = async (thread) => {
    const pages = await Promise.all([0, 1].map((index) => one(index, "GET", `/api/threads/${thread}/messages?limit=8`)));
    const shape = (index) => canonical(index, {
      activeLeafId: pages[index].body.activeLeafId,
      messages: pages[index].body.messages.map(({ id, parentId, role, kind, text, sendId, turnId, card, tool }) => ({
        id, parentId, role, kind, text, sendId, turnId, ...(tool ? { tool: { name: tool.name, ok: tool.ok } } : {}),
        ...(card ? { card: { kind: card.kind, requestId: card.requestId, answered: card.answered } } : {}),
      })),
    });
    return { node: shape(0), rust: shape(1), raw: pages };
  };
  return { seeded, one, both, canonical, noDivergence, busy, rows, divergences };
}

const view = (sides, label, value) => {
  if (!isDeepStrictEqual(value.rust, value.node)) {
    sides.divergences.push(`${label}\n    ${differences(value.node, value.rust).join("\n    ")}`);
  }
};

const EACH = [["node", 0], ["rust", 1]];

function assertTurnStayed(page, side, text) {
  const lines = page.body.messages;
  const asked = lines.find((line) => line.role === "user" && line.text === text);
  assert.ok(asked, `${side}: the request is not on the conversation it was sent on`);
  assert.equal(asked.parentId, "seed-line-40", `${side}: the request left its branch`);
  const reply = lines.find((line) => line.role === "bot" && line.kind === "text" && line.parentId === asked.id);
  assert.ok(reply, `${side}: no reply to the request on its conversation: ${JSON.stringify(lines.slice(lines.indexOf(asked)))}`);
  assert.equal(reply.turnSucceeded, true, `${side}: the turn did not succeed`);
  assert.equal(page.body.activeLeafId, lines.at(-1).id, `${side}: the turn's lines are not the branch tip`);
}

async function switchDuringTurn(t, format, afterLaunch) {
  const release = join(tmpdir(), `omb-release-${randomUUID()}`);
  t.after(() => rmSync(release, { force: true }));
  const sides = await rig(t, { format, hold: release });
  const { seeded, both, busy, rows, noDivergence, launched } = sides;
  const bot = `/api/bots/${seeded.bot}`;

  const picked = await both("POST", `${bot}/tasks/${seeded.firstTask}?messages=0`);
  assert.equal(picked.node.status, 200, JSON.stringify(picked.node));
  const quietBefore = await rows(seeded.active);
  view(sides, "the other conversation before the turn", quietBefore);
  const sent = await both("POST", `${bot}/messages`, { text: "Hold this turn", sendId: randomUUID() });
  assert.equal(sent.node.status, 202, JSON.stringify(sent.node));
  assert.equal(sent.raw.node.body.threadId, seeded.firstTask);
  await busy(true);
  if (afterLaunch) await launched(2);
  await both("GET", `${bot}?messages=0`);

  const moved = await both("POST", `${bot}/tasks/${seeded.active}?messages=5`);
  assert.equal(moved.node.status, 200, JSON.stringify(moved.node));
  assert.equal(moved.raw.node.body.bot.threadId, seeded.active);
  await both("GET", `${bot}?messages=5`);
  view(sides, "the running conversation while another is selected", await rows(seeded.firstTask));

  writeFileSync(release, "go");
  await busy(false);
  const ran = await rows(seeded.firstTask);
  view(sides, "the conversation that ran the turn", ran);
  const quietAfter = await rows(seeded.active);
  view(sides, "the selected conversation after the turn", quietAfter);
  const after = await both("GET", `${bot}?messages=5`);
  assert.equal(after.raw.node.body.bot.threadId, seeded.active);
  noDivergence();
  for (const [side, index] of EACH) {
    assertTurnStayed(ran.raw[index], side, "Hold this turn");
    assert.deepEqual(quietAfter[side], quietBefore[side], `${side}: the selected conversation changed`);
  }
}

const DISPATCH_GAP = "Rust diverges from pinned Node in claude_dispatch (start revalidation after a switch, the undelivered-answer line, lastThreadOrderAt, cwd, usage and turnId of the approval card); see verification/baselines/2026-12-25-b4-history/README.md";

for (const format of [3, 2]) {
  test(`switching the conversation while a turn runs keeps the turn on its thread like pinned Node on format ${format}`, {
    skip: process.platform === "win32", timeout: 240_000, todo: DISPATCH_GAP,
  }, (t) => switchDuringTurn(t, format, false));

  test(`switching the conversation after its engine started keeps the turn on its thread like pinned Node on format ${format}`, {
    skip: process.platform === "win32", timeout: 240_000, todo: DISPATCH_GAP,
  }, (t) => switchDuringTurn(t, format, true));
}

for (const format of [3, 2]) {
  test(`an approval asked before a switch stays on the turn's thread like pinned Node on format ${format}`, {
    skip: process.platform === "win32", timeout: 240_000, todo: DISPATCH_GAP,
  }, async (t) => {
    const sides = await rig(t, { format, asks: [{ tool_name: "Bash", input: { command: "echo switched" } }] });
    const { seeded, both, one, busy, rows, noDivergence } = sides;
    const bot = `/api/bots/${seeded.bot}`;

    await both("POST", `${bot}/tasks/${seeded.firstTask}?messages=0`);
    const quietBefore = await rows(seeded.active);
    const sent = await both("POST", `${bot}/messages`, { text: "Hold this turn", sendId: randomUUID() });
    assert.equal(sent.node.status, 202, JSON.stringify(sent.node));
    const cards = await Promise.all([0, 1].map((index) => waitFor(async () =>
      (await one(index, "GET", `/api/threads/${seeded.firstTask}/messages?limit=8`)).body.messages.find((line) => line.card?.requestId && !line.card.answered),
    20_000)));
    const requestIds = cards.map((line) => line.card.requestId);

    await both("POST", `${bot}/tasks/${seeded.active}?messages=5`);
    await both("GET", `${bot}?messages=5`);
    view(sides, "the asking conversation while another is selected", await rows(seeded.firstTask));

    const answer = (threadId) => (index) => ({ ...(threadId ? { threadId } : {}), requestId: requestIds[index], behavior: "allow" });
    const elsewhere = await both("POST", `${bot}/respond`, answer(seeded.active));
    const selected = await both("POST", `${bot}/respond`, answer());
    view(sides, "the card after answers aimed at the selected conversation", await rows(seeded.firstTask));
    view(sides, "the selected conversation after answers aimed at it", await rows(seeded.active));
    const answered = await both("POST", `${bot}/respond`, answer(seeded.firstTask));
    assert.equal(answered.node.status, 200, JSON.stringify(answered.node));

    await busy(false);
    const ran = await rows(seeded.firstTask);
    view(sides, "the conversation that asked after the turn", ran);
    view(sides, "the selected conversation after the turn", await rows(seeded.active));
    await both("GET", `${bot}?messages=5`);
    noDivergence();
    for (const [side, index] of EACH) {
      assert.deepEqual([elsewhere.raw[side].body, selected.raw[side].body], [{ ok: true, outcome: "unavailable" }, { ok: true, outcome: "unavailable" }],
        `${side}: an answer aimed at the selected conversation reached the card`);
      const card = ran.raw[index].body.messages.find((line) => line.card?.requestId === requestIds[index]);
      assert.equal(card?.card.answered, "allow", `${side}: the card was not answered on its conversation`);
      assertTurnStayed(ran.raw[index], side, "Hold this turn");
    }
  });
}

for (const format of [3, 2]) {
  test(`a send ID retried after a switch returns its first receipt like pinned Node on format ${format}`, {
    skip: process.platform === "win32", timeout: 240_000, todo: DISPATCH_GAP,
  }, async (t) => {
    const release = join(tmpdir(), `omb-release-${randomUUID()}`);
    t.after(() => rmSync(release, { force: true }));
    const sides = await rig(t, { format, hold: release });
    const { seeded, both, busy, rows, noDivergence } = sides;
    const bot = `/api/bots/${seeded.bot}`;
    const sendId = randomUUID();

    await both("POST", `${bot}/tasks/${seeded.firstTask}?messages=0`);
    const quietBefore = await rows(seeded.active);
    const first = await both("POST", `${bot}/messages`, { text: "Hold this turn", sendId });
    assert.equal(first.node.status, 202, JSON.stringify(first.node));
    await busy(true);
    await both("POST", `${bot}/tasks/${seeded.active}?messages=0`);

    const pinned = await both("POST", `${bot}/messages`, { threadId: seeded.firstTask, text: "Hold this turn", sendId });
    assert.equal(pinned.node.status, 202, JSON.stringify(pinned.node));
    const unpinned = await both("POST", `${bot}/messages`, { text: "Hold this turn", sendId });
    assert.equal(unpinned.node.status, 202, JSON.stringify(unpinned.node));

    writeFileSync(release, "go");
    await busy(false);
    const ran = await rows(seeded.firstTask);
    view(sides, "the conversation the send went to", ran);
    const selected = await rows(seeded.active);
    view(sides, "the selected conversation after the retries", selected);
    noDivergence();
    for (const [side, index] of EACH) {
      assert.equal(pinned.raw[side].body.message?.id, first.raw[side].body.message?.id, `${side}: a retry naming its thread made a new message`);
      assert.equal(ran.raw[index].body.messages.filter((line) => line.sendId === sendId).length, 1, `${side}: the send was saved twice on its conversation`);
      assertTurnStayed(ran.raw[index], side, "Hold this turn");
      // Pinned Node keys a send ID by conversation: a retry that names no thread after the switch is a new send to the selected one.
      assert.equal(unpinned.raw[side].body.threadId, seeded.active);
      assert.notDeepEqual(selected[side], quietBefore[side], `${side}: the retry without a thread did not reach the selected conversation`);
    }
  });
}
