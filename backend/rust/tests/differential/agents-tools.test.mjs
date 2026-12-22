import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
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
const seeder = fileURLToPath(new URL("../fixtures/agents-roster.mjs", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
const run = promisify(execFile);
const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";

async function call(server, method, path, body, headers) {
  const response = await fetch(server.url + path, {
    method, signal: AbortSignal.timeout(10_000),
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
  const child = spawn(binary, [], { stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: dir, OMB_DESKTOP_PARENT: "1", OMB_CLAUDE_DISPATCH: "1", ...env } });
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
  return { child, url, owner };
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
  return { child, url, owner };
}

/** Starts one side on a workspace of `spec.bots` (the first asks), holds a turn open, and hands back that turn's tokens. */
async function rig(t, side, spec) {
  const root = await mkdtemp(join(tmpdir(), `omb-agents-${side}-`));
  const children = [];
  const streams = [];
  t.after(async () => {
    streams.forEach((stream) => stream.close());
    await Promise.all(children.map((child) => waitForExit(child, { signal: "SIGTERM" })));
    await removeTempDir(root);
  });
  const dir = join(root, "workspace");
  await mkdir(dir);
  const seeded = await run(process.execPath, [seeder, dir, JSON.stringify(spec)], {
    env: { HOME: dir, OMB_DATA_DIR: dir, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 30_000,
  });
  const ids = JSON.parse(seeded.stdout.trim().split("\n").at(-1));
  await writeFile(join(dir, "environment-id"), randomUUID());
  const asker = ids[spec.bots[0].key];
  const owner = randomBytes(32).toString("base64url");
  const cli = join(root, "claude");
  const capture = join(root, "capture");
  const finish = join(root, "finish");
  await mkdir(capture);
  const executable = [process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(quote).join(" ");
  await writeFile(cli, [
    "#!/bin/sh",
    `settings=$(printf '%s\\n' "$@" | /usr/bin/awk 'seen{print;exit} /^--settings$/{seen=1}')`,
    `mcp=$(printf '%s\\n' "$@" | /usr/bin/awk 'seen{print;exit} /^--mcp-config$/{seen=1}')`,
    'case "$*" in *stream-json*)',
    '  if [ -n "$settings" ]; then',
    `  /bin/cp "$mcp" ${quote(join(capture, "mcp.json"))}`,
    '  waited=0',
    '  while [ -n "$OMB_HOOK_TOKEN_FILE" ] && [ ! -s "$OMB_HOOK_TOKEN_FILE" ] && [ "$waited" -lt 100 ]; do /bin/sleep 0.05; waited=$((waited + 1)); done',
    `  [ -n "$OMB_HOOK_TOKEN_FILE" ] && /bin/cp "$OMB_HOOK_TOKEN_FILE" ${quote(join(capture, "token"))}`,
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
    : await startRust(children, dir, owner, { HOME: root, PATH: process.env.PATH });
  const stream = await openSse(server.url + "/api/events?frames=thread", { [ownerHeader]: owner, "sec-fetch-site": "same-origin" });
  streams.push(stream);
  await stream.until((frame) => frame.kind === "hello");
  const sent = await call(server, "POST", `/api/bots/${asker.bot}/messages`, { threadId: asker.thread, text: "List the team.", sendId: randomUUID() });
  assert.equal(sent.status, 202, JSON.stringify(sent.body));
  await stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === asker.thread && frame.event.type === "turn.started");
  await waitFor(() => stat(join(capture, "token")).then(() => true, () => false), 15_000);
  const mcp = JSON.parse(await readFile(join(capture, "mcp.json"), "utf8")).mcpServers;
  const names = new Map(Object.entries(ids).flatMap(([key, one]) => [[one.bot, key], [one.thread, `${key}:thread`]]));
  const named = (value) => JSON.parse(JSON.stringify(value).replace(/[0-9a-f-]{36}/g, (id) => names.get(id) ?? id));
  const agent = (path, authorization = `Bearer ${mcp.agents.env.OMB_COMMS_TOKEN}`, method = "GET") => fetch(server.url + path, {
    method, signal: AbortSignal.timeout(10_000), headers: authorization ? { authorization } : {},
  }).then(async (response) => {
    const text = await response.text();
    return named({ status: response.status, body: text ? JSON.parse(text) : null });
  });
  const tools = (name, argumentsOf = {}, { token, url } = {}) => new Promise((resolve, reject) => {
    const env = { ...mcp.agents.env, PATH: process.env.PATH, HOME: tmpdir(), ...(token ? { OMB_COMMS_TOKEN: token } : {}), ...(url ? { OMB_HARNESS_URL: url } : {}) };
    const [command, args, cwd] = side === "node"
      ? [process.execPath, [upstreamPath("server/drivers/agents-proxy.ts")], upstreamPath(".")]
      : [binary, ["mcp", "agents"], root];
    const child = spawn(command, args, { cwd, env, stdio: ["pipe", "pipe", "inherit"] });
    const timer = setTimeout(() => { child.kill(); reject(new Error(`no answer to ${name}`)); }, 20_000);
    let out = "";
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      out += chunk;
      const lines = out.split("\n").filter(Boolean);
      const answer = lines.map((line) => JSON.parse(line)).find((frame) => frame.id === 2);
      if (!answer) return;
      clearTimeout(timer);
      child.kill();
      resolve(named(answer));
    });
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: {} }) + "\n");
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id: 2, method: "tools/call", params: { name, arguments: argumentsOf } }) + "\n");
  });
  return {
    ids, agent, named, server, finish, tools,
    hooks: `Bearer ${(await readFile(join(capture, "token"), "utf8")).trim()}`,
    token: `Bearer ${mcp.agents.env.OMB_COMMS_TOKEN}`,
    end: async () => {
      await writeFile(finish, "ok");
      await stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === asker.thread && frame.event.type === "turn.completed", 15_000).catch(() => undefined);
    },
  };
}

async function both(t, spec, trace) {
  const [node, rust] = await Promise.all(["node", "rust"].map(async (side) => trace(await rig(t, side, spec))));
  return { node, rust };
}

const bot = (key, fields = {}) => ({ key, name: key, ...fields });

const askers = async (rigged) => ({
  list: await rigged.agent("/api/internal/agents"),
  noToken: await rigged.agent("/api/internal/agents", null),
  forged: await rigged.agent("/api/internal/agents", `Bearer ${"ab".repeat(32)}`),
  hooksToken: await rigged.agent("/api/internal/agents", rigged.hooks),
  selfOwn: (await rigged.agent(`/api/internal/agents?self=${rigged.ids.asker.bot}`)).status,
  selfOther: await rigged.agent(`/api/internal/agents?self=${rigged.ids.peer.bot}`),
  botIdOther: await rigged.agent(`/api/internal/agents?botId=${rigged.ids.peer.bot}`),
  threadOther: await rigged.agent(`/api/internal/agents?fromThreadId=${rigged.ids.peer.thread}`),
  hooksOnly: await rigged.agent("/api/internal/hook", rigged.token),
});

test("GET /api/internal/agents lists the reachable bots and refuses a wrong caller like pinned Node", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const spec = {
    bots: [
      bot("asker", { section: "Ops", title: "Lead", description: "Asks" }),
      bot("peer", { section: "Ops", title: "Analyst", description: "x".repeat(300) }),
      bot("elsewhere", { section: "Zeta" }),
      bot("general"),
      bot("archived", { patch: { hidden: true } }),
      bot("late", { section: " ops " }),
    ],
  };
  const { node, rust } = await both(t, spec, askers);
  assert.equal(node.list.status, 200, JSON.stringify(node.list));
  assert.deepEqual(node.list.body.bots.map((one) => one.id), ["peer", "general", "maus", "late", "elsewhere"]);
  assert.equal(node.noToken.status, 401);
  assert.equal(node.hooksToken.status, 403);
  assert.deepEqual(rust, node);
});

test("a closed or chief-only department rule narrows the list like pinned Node", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const bots = [
    bot("asker", { section: "Ops", patch: { chiefOfStaff: true } }),
    bot("peer", { section: "Ops" }),
    bot("elsewhere", { section: "Zeta" }),
    bot("chief", { section: "Zeta", patch: { chiefOfStaff: true } }),
    bot("managed", { section: "Yard", patch: { chiefOfStaff: true, managedSections: ["Zeta"] } }),
    bot("general"),
  ];
  const lists = {};
  for (const [label, coordination] of [
    ["closed", { reach: "closed", enabled: false, mode: "all" }],
    ["chiefs", { reach: "chiefs", enabled: false, mode: "all" }],
    ["coordinator", { coordinator: true, enabled: false, mode: "all" }],
  ]) {
    const { node, rust } = await both(t, { bots, coordination }, async (rigged) => (await rigged.agent("/api/internal/agents")));
    assert.equal(node.status, 200, JSON.stringify(node));
    assert.deepEqual(rust, node, label);
    lists[label] = node.body.bots.map((one) => one.id);
  }
  assert.notDeepEqual(lists.closed, lists.chiefs);
  assert.notDeepEqual(lists.closed, lists.coordinator);
  assert.ok(!lists.closed.includes("elsewhere"));
});

test("an ended turn's token no longer lists bots like pinned Node", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const spec = { bots: [bot("asker"), bot("peer", { section: "Ops" })] };
  const { node, rust } = await both(t, spec, async (rigged) => {
    const before = await rigged.agent("/api/internal/agents");
    await rigged.end();
    return { before, after: await rigged.agent("/api/internal/agents"), hooksAfter: await rigged.agent("/api/internal/agents", rigged.hooks) };
  });
  assert.equal(node.before.status, 200);
  assert.equal(node.after.status, 401, JSON.stringify(node));
  assert.deepEqual(rust, node);
});

test("the list_bots tool answers like pinned Node's agents server", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const spec = {
    bots: [
      bot("asker", { section: "Ops" }),
      bot("peer", { section: "Ops", title: "Analyst", description: "x".repeat(300) }),
      bot("elsewhere", { section: "Zeta" }),
      bot("archived", { patch: { hidden: true } }),
    ],
  };
  const { node, rust } = await both(t, spec, async (rigged) => ({
    listed: await rigged.tools("list_bots"),
    forged: await rigged.tools("list_bots", {}, { token: "ab".repeat(32) }),
    hooks: await rigged.tools("list_bots", {}, { token: rigged.hooks.slice("Bearer ".length) }),
    ended: await (async () => { await rigged.end(); return rigged.tools("list_bots"); })(),
  }));
  assert.equal(node.listed.result.isError, false, JSON.stringify(node.listed));
  assert.match(node.listed.result.content[0].text, /- peer — Analyst/);
  assert.equal(node.forged.result.isError, true);
  assert.deepEqual(rust, node);
});
