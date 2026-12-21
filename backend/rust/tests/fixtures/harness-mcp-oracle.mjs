// Pinned Node's own MCP servers and internal routes, observed for the Rust differential: the agents and phone stdio
// servers' answers per launch environment, and the data and hook routes' answers to each probe while a real turn holds
// its capabilities and after it ends. Prints one JSON object.
import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { mkdtemp, readFile, writeFile } from "node:fs/promises";
import { copyFileSync, mkdirSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { promisify } from "node:util";
import { removeTempDir } from "../../../../server/testing/cleanup.ts";

const source = new URL("../../../../", import.meta.url).pathname;
const run = promisify(execFile);
const [scenariosArg] = process.argv.slice(2);
const { profiles, frames, dataFrames, probes, ended } = JSON.parse(await readFile(scenariosArg, "utf8"));

/** Each frame's answer, as answered, ended by a ping whose answer marks that every earlier frame was read. */
function session(args, env, sent = frames) {
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, args, { cwd: source, env: { PATH: process.env.PATH, HOME: tmpdir(), ...env }, stdio: ["pipe", "pipe", "pipe"] });
    let out = "";
    let err = "";
    let ending = false;
    const timer = setTimeout(() => { child.kill(); reject(new Error(`no answer from ${args.join(" ")}: ${err}`)); }, 20_000);
    child.stdout.setEncoding("utf8");
    child.stderr.setEncoding("utf8");
    child.stderr.on("data", (chunk) => { err += chunk; });
    child.stdout.on("data", (chunk) => {
      out += chunk;
      const lines = out.split("\n").slice(0, -1).filter(Boolean);
      if (!ending && lines.some((line) => JSON.parse(line).id === "oracle-end")) {
        ending = true;
        clearTimeout(timer);
        // A call that waits on the harness may still answer after the ping.
        setTimeout(() => {
          child.kill();
          resolve(out.split("\n").slice(0, -1).filter((line) => line && JSON.parse(line).id !== "oracle-end"));
        }, 1_000);
      }
    });
    for (const frame of sent) child.stdin.write(`${typeof frame === "string" ? frame : JSON.stringify(frame)}\n`);
    child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id: "oracle-end", method: "ping" })}\n`);
  });
}

const stdio = { agents: {}, phone: await session(["server/drivers/phone-proxy.ts"], {}) };
for (const [name, env] of Object.entries(profiles)) stdio.agents[name] = await session(["server/drivers/agents-proxy.ts"], env);

async function lines(path) {
  try {
    return (await readFile(path, "utf8")).split("\n").filter(Boolean).map((line) => JSON.parse(line));
  } catch (error) {
    if (error.code === "ENOENT") return [];
    throw error;
  }
}

async function freePort() {
  const server = createServer();
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  await new Promise((resolve) => server.close(resolve));
  return port;
}

/** The pinned server as scripts/control-omb.ts starts its verification fixture: fake Claude CLI, a private home and
 * data folder, and the desktop-parent hook that admits the owner token. */
async function launch(fixtureEnv, seeded) {
  const port = await freePort();
  const url = `http://127.0.0.1:${port}`;
  const dataDir = await mkdtemp(join(tmpdir(), "omb-harness-mcp-data-"));
  const fixtureTemp = join(dataDir, "tmp");
  mkdirSync(fixtureTemp, { recursive: true });
  for (const name of ["bots.json", "groups.json", "registry.db", "registry.generation", "data-format.json", "messages.db", "environment-id"]) {
    copyFileSync(join(seeded, name), join(dataDir, name));
  }
  writeFileSync(join(dataDir, "config.json"), JSON.stringify({
    features: { smartSetupChoices: false },
    instances: { claude: { driver: "claudeAgent", displayName: "Verification fixture", config: { cli: join(source, "server/testing/fake-claude-cli.ts") } } },
  }));
  const env = {
    HOME: dataDir, USERPROFILE: dataDir, APPDATA: join(dataDir, "AppData", "Roaming"), LOCALAPPDATA: join(dataDir, "AppData", "Local"),
    XDG_CONFIG_HOME: join(dataDir, ".config"), XDG_CACHE_HOME: join(dataDir, ".cache"), XDG_DATA_HOME: join(dataDir, ".local", "share"),
    TEMP: fixtureTemp, TMP: fixtureTemp, TMPDIR: fixtureTemp, HERMES_HOME: join(dataDir, ".hermes"), OMB_DATA_DIR: dataDir,
    OMB_PORT: String(port), OMB_WEBHOOK_PORT: String(port + 1), FAKE_CLAUDE_MODE: "happy", FAKE_CLAUDE_DUMP: join(dataDir, "fake-claude-dump.json"),
    PATH: dirname(process.execPath), OMB_TEST_SEALED_PATH: "1", OMB_DISABLE_ANNOUNCEMENTS: "1", OMB_DISABLE_MODEL_MANIFEST_FETCH: "1",
    OMB_BOTS_SAVE_CHECK: "1", OMB_THREAD_ROWS_CHECK: "1", OMB_BUG_REPORT_URL: "http://127.0.0.1:9/api/bug-reports", ...fixtureEnv,
  };
  let log = "";
  const child = spawn(process.execPath, ["--experimental-strip-types", "--import", new URL("../../../../server/testing/desktop-parent.mjs", import.meta.url).href,
    join(source, "server/index.ts")], { cwd: source, env, stdio: ["ignore", "pipe", "pipe"] });
  child.stdout.on("data", (chunk) => { log = (log + chunk).slice(-4_000); });
  child.stderr.on("data", (chunk) => { log = (log + chunk).slice(-4_000); });
  const close = async () => {
    if (child.exitCode === null && child.signalCode === null) {
      child.kill("SIGTERM");
      await new Promise((resolve) => child.once("exit", resolve));
    }
    await removeTempDir(dataDir);
  };
  for (let attempt = 0; ; attempt++) {
    if (child.exitCode !== null) { await close(); throw new Error(`pinned server exited: ${log}`); }
    try {
      const health = await (await fetch(`${url}/api/health`, { signal: AbortSignal.timeout(1_000) })).json();
      if (health.app === "openmausbot") break;
    } catch {}
    if (attempt > 150) { await close(); throw new Error(`pinned server never became ready: ${log}`); }
    await delay(150);
  }
  return { info: { url, dataDir }, close };
}

const workspace = await mkdtemp(join(tmpdir(), "omb-harness-mcp-seed-"));
const logs = await mkdtemp(join(tmpdir(), "omb-harness-mcp-logs-"));
let node;
try {
  await run(process.execPath, [join(source, "backend/rust/tests/fixtures/task-rollback.mjs"), workspace, "seed-http", randomUUID()], {
    env: { HOME: workspace, OMB_DATA_DIR: workspace, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 15_000,
  });
  await writeFile(join(workspace, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const release = join(logs, "release");
  const launches = join(logs, "launches.jsonl");
  node = await launch({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", OMB_VERIFY_LOOPBACK_ONLY: "1",
    FAKE_CLAUDE_EXIT_AFTER_TURN: "1",
    FAKE_CLAUDE_LAUNCHES: launches, FAKE_CLAUDE_RELEASE: release, FAKE_CLAUDE_REPLIES: JSON.stringify(["Harness oracle reply"]),
    FAKE_CLAUDE_TOOL_CALLS: JSON.stringify([{ name: "Bash", input: { command: "true" }, hold: true }]),
  }, workspace);
  const url = node.info.url;
  const headers = { "sec-fetch-site": "same-origin", "x-openmausbot-desktop-owner": owner, "content-type": "application/json" };
  const bot = (await (await fetch(`${url}/api/bots?messages=50`, { headers })).json()).bots[0];
  const sent = await fetch(`${url}/api/bots/${bot.id}/messages`, {
    method: "POST", headers: { ...headers, origin: url }, body: JSON.stringify({ threadId: bot.threadId, text: "Hold a tool call", sendId: randomUUID() }),
  });
  assert.equal(sent.status, 202, await sent.text());
  let mcp;
  for (let attempt = 0; !mcp; attempt++) {
    assert.ok(attempt < 400, "the turn's process recorded its MCP config");
    const argv = (await lines(launches)).map((launch) => launch.argv).find((args) => args.includes("--mcp-config"));
    mcp = argv && await readFile(argv[argv.indexOf("--mcp-config") + 1], "utf8");
    if (!mcp) await delay(50);
  }
  const servers = JSON.parse(mcp).mcpServers;
  const digest = createHash("sha256").update(`${bot.id}\0${bot.threadId}`).digest("hex").slice(0, 24);
  const tokenFile = join(node.info.dataDir, "hook-tokens", digest, "token");
  for (let attempt = 0; ; attempt++) {
    const page = await (await fetch(`${url}/api/threads/${bot.threadId}/messages`, { headers })).json();
    if (page.messages.some((message) => message.kind === "activity")) break;
    assert.ok(attempt < 400, "the held tool call reached the conversation");
    await delay(50);
  }
  const tokens = {
    none: null,
    forged: `Bearer ${randomBytes(32).toString("hex")}`,
    lowercase: `bearer ${servers.data.env.OMB_MCP_TOKEN_DATA}`,
    data: `Bearer ${servers.data.env.OMB_MCP_TOKEN_DATA}`,
    agents: `Bearer ${servers.agents.env.OMB_COMMS_TOKEN}`,
    phone: `Bearer ${servers.phone.env.OMB_PHONE_TOKEN}`,
    hooks: `Bearer ${(await readFile(tokenFile, "utf8")).trim()}`,
  };
  const probe = async ({ method = "POST", path, token, body, rawBody, bytes }) => {
    const response = await fetch(`${url}${path}`, {
      method,
      headers: { "content-type": "application/json", ...(tokens[token] ? { authorization: tokens[token] } : {}) },
      ...(method === "GET" ? {} : { body: bytes ? "x".repeat(bytes) : rawBody ?? JSON.stringify(body ?? {}) }),
    });
    return { status: response.status, body: await response.text() };
  };
  const live = [];
  for (const one of probes) live.push(await probe(one));
  const dataProxy = await session(["server/harness-mcp-proxy.ts", "data"], { OMB_MCP_TOKEN_DATA: servers.data.env.OMB_MCP_TOKEN_DATA, OMB_HARNESS_URL: url }, dataFrames);
  await writeFile(release, "");
  for (let attempt = 0; ; attempt++) {
    const page = await (await fetch(`${url}/api/threads/${bot.threadId}/messages`, { headers })).json();
    if (page.messages.some((message) => message.role === "bot" && message.text === "Harness oracle reply")) break;
    assert.ok(attempt < 400, "the turn ended after its release");
    await delay(50);
  }
  await delay(200);
  const after = [];
  for (const one of ended) after.push(await probe(one));
  process.stdout.write(`${JSON.stringify({ stdio, live, after, dataProxy, mcpServers: Object.keys(servers) })}\n`);
} finally {
  await node?.close();
  await removeTempDir(workspace);
  await removeTempDir(logs);
}
