// A running Codex turn's OpenMausBot mounts (agents, data, phone), called the way the engine calls them: each mount's
// command, arguments and environment are read from the app-server process that the turn started, then spoken to over
// stdio. Pinned Node and the Rust server must answer alike, and no token may sit in the app-server's arguments.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { startCodexPlace, waitFor } from "./codex-chat-rig.mjs";

const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g;

/** Test-only: a process's own environment, which `ps` shows for the user's own processes. */
function mountsOf(pid) {
  const args = execFileSync("ps", ["-o", "args=", "-p", String(pid)]).toString();
  const environment = execFileSync("ps", ["eww", "-p", String(pid)]).toString();
  const found = {};
  for (const [, name, key, value] of args.matchAll(/-c mcp_servers\.([a-z_]+)\.(command|args|env_vars)=(\S+)/g)) (found[name] ??= {})[key] = JSON.parse(value);
  const mounts = Object.fromEntries(Object.entries(found).map(([name, mount]) => [name, {
    command: mount.command,
    args: mount.args,
    env: Object.fromEntries(mount.env_vars.map((variable) => [variable, new RegExp(` ${variable}=(\\S*)`).exec(environment)?.[1]]).filter(([, value]) => value !== undefined)),
  }]));
  return { args, mounts };
}

const callTool = (mount, tool) => new Promise((resolve, reject) => {
  const child = spawn(mount.command, mount.args, { env: { PATH: process.env.PATH, HOME: process.env.HOME, ...mount.env }, stdio: ["pipe", "pipe", "ignore"] });
  const timer = setTimeout(() => { child.kill(); reject(new Error(`${tool} timed out`)); }, 20_000);
  const send = (frame) => child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", ...frame })}\n`);
  createInterface({ input: child.stdout }).on("line", (line) => {
    const frame = JSON.parse(line);
    if (frame.id === 1) { send({ method: "notifications/initialized" }); send({ id: 2, method: "tools/call", params: { name: tool, arguments: {} } }); }
    if (frame.id === 2) { clearTimeout(timer); child.kill(); resolve(frame.result); }
  });
  send({ id: 1, method: "initialize", params: { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "test", version: "1" } } });
});

async function results(kind, format) {
  const place = await startCodexPlace(kind, format, { fake: { FAKE_CODEX_COMMAND_GATE: join(tmpdir(), `omb-codex-gate-${Math.random()}`) } });
  try {
    await place.listen();
    await place.send("Say hello");
    let start;
    await waitFor(async () => (start = (await place.calls()).find((call) => call.method === "thread/start")) && (await place.messages()).some((row) => row.kind === "activity"), 30_000);
    const { args, mounts } = mountsOf(start.pid);
    for (const [name, mount] of Object.entries(mounts)) for (const [variable, value] of Object.entries(mount.env)) {
      if (/TOKEN/.test(variable)) assert.ok(value && !args.includes(value), `${name}: ${variable} is in the environment and not in the arguments`);
    }
    const answered = {};
    for (const [mount, tool] of [["agents", "list_bots"], ["data", "data_describe"], ["openmausbot_phone", "status"]]) {
      answered[`${mount}.${tool}`] = JSON.parse(JSON.stringify(await callTool(mounts[mount], tool)).replace(UUID, "<id>"));
    }
    return { mounts: Object.keys(mounts), answered };
  } finally {
    await place.close();
  }
}

for (const format of [2, 3]) {
  test(`a tool call through each OpenMausBot mount of a Codex turn answers like pinned Node on a format ${format} directory`, { timeout: 120_000 }, async () => {
    const node = await results("node", format);
    const rust = await results("rust", format);
    assert.deepEqual(rust, node);
  });
}
