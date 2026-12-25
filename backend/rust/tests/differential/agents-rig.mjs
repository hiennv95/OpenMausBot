import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { openSse } from "../../../../server/testing/sse.ts";
import { freePortBlock } from "../../../../server/testing/ports.ts";
import { verificationServerArgs, verificationServerEnvironment } from "../../../../scripts/control-omb.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

export const binary = process.env.OMB_RUST_DISPATCH_BIN ?? process.env.OMB_RUST_BIN
  ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const seeder = fileURLToPath(new URL("../fixtures/agents-roster.mjs", import.meta.url));
export const ownerHeader = "x-openmausbot-desktop-owner";
export const run = promisify(execFile);
export const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";

export async function call(server, method, path, body, headers) {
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
export async function rig(t, side, spec) {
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
    ...spec.config,
  }));
  for (const [name, text] of Object.entries(spec.files ?? {})) await writeFile(join(dir, name), text);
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
  mcp.agents ??= { env: { OMB_COMMS_TOKEN: "absent" } };
  const names = new Map(Object.entries(ids).flatMap(([key, one]) => [[one.bot, key], [one.thread, `${key}:thread`]]));
  const named = (value) => JSON.parse(JSON.stringify(value).replace(/[0-9a-f-]{36}/g, (id) => names.get(id) ?? id));
  const agent = (path, authorization = `Bearer ${mcp.agents.env.OMB_COMMS_TOKEN}`, method = "GET", body) => fetch(server.url + path, {
    method, signal: AbortSignal.timeout(10_000),
    headers: { ...(authorization ? { authorization } : {}), ...(body === undefined ? {} : { "content-type": "application/json" }) },
    ...(body === undefined ? {} : { body: typeof body === "string" ? body : JSON.stringify(body) }),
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
      const lines = out.split("\n").slice(0, -1).filter(Boolean);
      const answer = lines.map((line) => JSON.parse(line)).find((frame) => frame.id === 2);
      if (!answer) return;
      clearTimeout(timer);
      child.kill();
      resolve(named(answer));
    });
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: {} }) + "\n");
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id: 2, method: "tools/call", params: { name, arguments: argumentsOf } }) + "\n");
  });
  const turn = async (key) => {
    await rm(join(capture, "token"), { force: true });
    await rm(finish, { force: true });
    const target = ids[key];
    const sent = await call(server, "POST", `/api/bots/${target.bot}/messages`, { threadId: target.thread, text: "Next.", sendId: randomUUID() });
    assert.equal(sent.status, 202, JSON.stringify(sent.body));
    await waitFor(() => stat(join(capture, "token")).then(() => true, () => false), 15_000);
    const env = JSON.parse(await readFile(join(capture, "mcp.json"), "utf8")).mcpServers.agents.env;
    assert.equal(env.OMB_BOT_ID, target.bot);
    return `Bearer ${env.OMB_COMMS_TOKEN}`;
  };
  return {
    ids, agent, named, server, finish, tools, turn, dir,
    after: async (action) => {
      await rm(join(capture, "token"), { force: true });
      await rm(finish, { force: true });
      await action();
      await waitFor(() => stat(join(capture, "token")).then(() => true, () => false), 15_000);
      return `Bearer ${JSON.parse(await readFile(join(capture, "mcp.json"), "utf8")).mcpServers.agents.env.OMB_COMMS_TOKEN}`;
    },
    done: async (thread) => {
      await writeFile(finish, "ok");
      await stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === thread && frame.event.type === "turn.completed", 15_000);
    },
    hooks: `Bearer ${(await readFile(join(capture, "token"), "utf8")).trim()}`,
    token: `Bearer ${mcp.agents.env.OMB_COMMS_TOKEN}`,
    end: async () => {
      await writeFile(finish, "ok");
      await stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === asker.thread && frame.event.type === "turn.completed", 15_000).catch(() => undefined);
    },
  };
}

export async function both(t, spec, trace) {
  const [node, rust] = await Promise.all(["node", "rust"].map(async (side) => trace(await rig(t, side, spec))));
  return { node, rust };
}

export const bot = (key, fields = {}) => ({ key, name: key, ...fields });

