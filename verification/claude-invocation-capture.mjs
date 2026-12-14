import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { mkdir, mkdtemp, readFile, realpath, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { cpSync } from "node:fs";
import { readdir } from "node:fs/promises";
import { launchVerificationServer, upstreamPath } from "./upstream-source.mjs";
import { removeTempDir } from "../server/testing/cleanup.ts";
import { verificationServerEnvironment } from "../scripts/control-omb.ts";

const run = promisify(execFile);
const reply = "Engine invocation fixture reply";
const ownerHeader = "x-openmausbot-desktop-owner";
const fakeCli = fileURLToPath(new URL("../server/testing/fake-claude-cli.ts", import.meta.url));
const [output, rawOutput] = process.argv.slice(2);
assert.ok(output, "usage: claude-invocation-capture.mjs <golden dir> [raw dir]");

async function seed(operation) {
  const root = await mkdtemp(join(tmpdir(), "omb-claude-invocation-"));
  await run(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, operation, randomUUID()], {
    env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 15_000,
  });
  await writeFile(join(root, "environment-id"), randomUUID());
  return root;
}

/** What the Rust prompt builder reads from a data directory: records, settings, department contexts, skills and memory. */
const PROMPT_INPUTS = [/^bots\.json$/, /^config\.json$/, /^section-contexts\.json$/, /^skill-state\/[^/]+\/skills\.json$/,
  /^workspaces\/[^/]+\/skills\/[^/]+\/SKILL\.md$/, /^workspaces\/[^/]+\/MEMORY\.md$/, /^workspaces\/[^/]+\/memory\/[^/]+$/];

async function promptInputs(dataDir) {
  const files = {};
  for (const entry of await readdir(dataDir, { recursive: true, withFileTypes: true })) {
    if (!entry.isFile()) continue;
    const path = join(entry.parentPath, entry.name).slice(dataDir.length + 1);
    if (PROMPT_INPUTS.some((pattern) => pattern.test(path))) files[path] = await readFile(join(dataDir, path), "utf8");
  }
  return Object.fromEntries(Object.entries(files).sort(([a], [b]) => (a < b ? -1 : 1)));
}

async function lines(path) {
  try {
    return (await readFile(path, "utf8")).split("\n").filter(Boolean).map((line) => JSON.parse(line));
  } catch (error) {
    if (error.code === "ENOENT") return [];
    throw error;
  }
}

/** Turns on a fresh pinned Node server over a copy of `workspace`, each in a process of its own: each turn's process and
 * what it was handed. */
async function turns(workspace, texts, configure = () => {}) {
  const owner = randomBytes(32).toString("base64url");
  const logs = await mkdtemp(join(tmpdir(), "omb-claude-invocation-logs-"));
  const files = {
    launches: join(logs, "launches.jsonl"), stdin: join(logs, "stdin.jsonl"), init: join(logs, "init.json"),
  };
  const parentEnv = {
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", FAKE_CLAUDE_EXIT_AFTER_TURN: "1",
    FAKE_CLAUDE_TOOL_CALLS: "[]", FAKE_CLAUDE_REPLIES: JSON.stringify([reply]), FAKE_CLAUDE_LAUNCH_FILES: "1",
    FAKE_CLAUDE_LAUNCHES: files.launches, FAKE_CLAUDE_STDIN_LOG: files.stdin, FAKE_CLAUDE_INIT_DUMP: files.init,
  };
  const seeded = JSON.parse(await readFile(join(workspace, "bots.json"), "utf8"));
  const roster = seeded.length > 1
    ? { starter: seeded.find((record) => record.name === "Fixture Starter").id, members: seeded.map((record) => record.id) }
    : undefined;
  const node = await launchVerificationServer(parentEnv, undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (config, dir) => {
    configure(config);
    cpSync(workspace, dir, { recursive: true, force: true, filter: (path) => !/data-dir-lease|\.lock$|-shm$/.test(path) });
  }, roster);
  try {
    const url = node.info.url;
    const headers = { "sec-fetch-site": "same-origin", [ownerHeader]: owner, "content-type": "application/json" };
    const bots = (await (await fetch(`${url}/api/bots?messages=50`, { headers })).json()).bots;
    const bot = bots.find((record) => record.name === "Fixture Starter");
    const recorded = [];
    for (const text of texts) {
      const sent = await fetch(`${url}/api/bots/${bot.id}/messages`, {
        method: "POST", headers: { ...headers, origin: url },
        body: JSON.stringify({ threadId: bot.threadId, text, sendId: randomUUID() }),
      });
      assert.equal(sent.status, 202, await sent.text());
      for (let attempt = 0; ; attempt++) {
        const page = await (await fetch(`${url}/api/threads/${bot.threadId}/messages`, { headers })).json();
        if (page.messages.filter((message) => message.role === "bot" && message.text === reply).length > recorded.length) break;
        assert.ok(attempt < 300, `${url} never stored the engine reply`);
        await delay(50);
      }
      const dump = JSON.parse(await readFile(node.fixtureDumpPath, "utf8"));
      const init = JSON.parse(await readFile(files.init, "utf8"));
      assert.equal(init.pid, dump.pid, "the initialize dump belongs to the turn's process");
      for (let attempt = 0; (await lines(files.launches)).some((launch) => launch.pid === dump.pid) === false; attempt++) {
        assert.ok(attempt < 100, "the turn's process recorded its launch");
        await delay(20);
      }
      recorded.push({ dump, init });
      for (let attempt = 0; recorded.length < texts.length; attempt++) {
        try {
          process.kill(dump.pid, 0);
        } catch {
          break;
        }
        assert.ok(attempt < 200, "the turn's process exits after its turn");
        await delay(50);
      }
    }
    const inputs = await promptInputs(node.info.dataDir);
    const others = bots.filter((record) => record.id !== bot.id).flatMap((record) => [record.id, record.threadId]);
    const launches = await lines(files.launches);
    const stdin = await lines(files.stdin);
    const port = Number(new URL(url).port);
    const [realData, realLogs] = [await realpath(node.info.dataDir), await realpath(logs)];
    const launcherEnv = verificationServerEnvironment({ ...parentEnv, OMB_VERIFY_LOOPBACK_ONLY: "1", OMB_VERIFY_UPSTREAM_SOURCE: upstreamPath(".") }, node.info.dataDir, port);
    return recorded.map(({ dump, init }) => ({
      raw: {
        dump, init,
        launch: launches.find((launch) => launch.pid === dump.pid),
        stdin: stdin.filter((entry) => entry.pid === dump.pid).map((entry) => entry.chunk).join(""),
        otherLaunches: launches.filter((launch) => !recorded.some((turn) => turn.dump.pid === launch.pid)).map((launch) => launch.argv),
      },
      known: { dataDir: node.info.dataDir, realData, logs, realLogs, port, botId: bot.id, threadId: bot.threadId, launcherEnv, inputs, others },
    }));
  } finally {
    await node.close();
    await removeTempDir(logs);
  }
}

const scenarios = {};
const roots = [];
try {
  const fresh = await seed("seed-http");
  roots.push(fresh);
  [scenarios["new-thread"], scenarios["resumed-thread"]] = await turns(fresh, ["Describe the engine invocation", "And the second turn"]);
  const model = await seed("seed-model");
  roots.push(model);
  [scenarios["model-selection"]] = await turns(model, ["Describe the engine invocation"]);
  const soul = await seed("seed-prompt-soul");
  roots.push(soul);
  [scenarios["soul-and-rules"]] = await turns(soul, ["Describe the engine invocation"], (config) => {
    config.everyBotRules = "Reply in British English.\nNever schedule meetings before 10:00.";
    config.profile = { ...config.profile, name: "Ada Fixture", aboutMe: "Ada runs the \"fixture\" lab and prefers metric units." };
  });
  const department = await seed("seed-prompt-department");
  roots.push(department);
  [scenarios.department] = await turns(department, ["Describe the engine invocation"]);
  const skills = await seed("seed-prompt-skills");
  roots.push(skills);
  [scenarios.skills] = await turns(skills, ["Describe the engine invocation"]);
} finally {
  for (const root of roots) await removeTempDir(root);
}
if (rawOutput) {
  await mkdir(rawOutput, { recursive: true });
  for (const [name, scenario] of Object.entries(scenarios)) await writeFile(join(rawOutput, `${name}.json`), JSON.stringify(scenario, null, 2));
}

/** macOS sets this on every process, so the server has it beyond what its launcher gave it. */
const RUNTIME_ENV = ["__CF_USER_TEXT_ENCODING"];
/** What the pinned driver, the Agent SDK (on loading, on each query and in its transport) and spawnCli add for a turn. */
const TURN_ENV = [
  "NoDefaultCurrentDirectoryInExePath", "BASH_MAX_TIMEOUT_MS", "NPM_CONFIG_LOGLEVEL", "CLAUDE_CODE_DISABLE_TERMINAL_TITLE", "OMB_HOOK_URL", "OMB_HOOK_TOKEN_FILE",
  "CLAUDE_CODE_DISABLE_CRON", "CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "OMB_MCP_CLOCK_DIR", "CLAUDE_CODE_ENTRYPOINT",
  "CLAUDE_AGENT_SDK_VERSION", "CLAUDE_CODE_SDK_READS_SESSION_STATE", "OMB_ENGINE_TAG",
];
const VOLATILE_PREFIX = "<system-reminder>\nThis part of your instructions changes from turn to turn, so it arrives here instead of in the system prompt. It replaces any earlier copy:\n\n";
const VOLATILE_SUFFIX = "\n</system-reminder>\n\n";
const digest = (botId, threadId) => createHash("sha256").update(`${botId}\0${threadId}`).digest("hex").slice(0, 24);
const sorted = (record) => Object.fromEntries(Object.entries(record).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)));

async function golden(name, { raw, known }, sessionOf) {
  const { launch, dump, init } = raw;
  const argv = launch.rawArgv;
  const flag = (name) => (argv.includes(name) ? argv[argv.indexOf(name) + 1] : undefined);
  const sessionId = flag("--session-id") ?? flag("--resume");
  assert.ok(sessionId, "the launch names its session");
  const settingsPath = flag("--settings"), mcpPath = flag("--mcp-config");
  const privateDir = dirname(settingsPath);
  assert.equal(dirname(mcpPath), privateDir, "settings and MCP config share one private folder");
  assert.equal(launch.settingsFile?.path, settingsPath);
  assert.equal(launch.mcpConfigFile?.path, mcpPath);
  const mcp = JSON.parse(launch.mcpConfigFile.contents);
  const settings = JSON.parse(launch.settingsFile.contents);
  assert.deepEqual(mcp, dump.mcpConfig, "the dumped MCP config is the launch file");
  assert.deepEqual(settings, dump.settings, "the dumped settings are the launch file");

  const env = dump.env;
  const hostEnv = Object.fromEntries(Object.entries(env).filter(([key]) => !TURN_ENV.includes(key)));
  for (const [key, value] of Object.entries(hostEnv)) {
    if (RUNTIME_ENV.includes(key)) continue;
    assert.equal(value, known.launcherEnv[key], `${key} reaches the turn as the launcher set it on the server`);
  }
  assert.equal(env.OMB_HOOK_TOKEN_FILE, join(known.dataDir, "hook-tokens", digest(known.botId, known.threadId), "token"),
    "the hook token file is named by the bot and thread digest");

  const lines = raw.stdin.split("\n");
  assert.equal(lines.at(-1), "", "stdin ends with a newline");
  const frames = lines.slice(0, -1);
  const initialize = JSON.parse(frames[0]);
  assert.deepEqual(initialize.request, init.request, "the first stdin frame is the initialize the CLI answered");
  const user = JSON.parse(frames[1]);
  const content = user.message.content;
  assert.ok(content.startsWith(VOLATILE_PREFIX), "the launch's first message carries the volatile half");
  const volatileEnd = content.indexOf(VOLATILE_SUFFIX);
  const mounts = Object.entries(mcp.mcpServers).map(([server, mount]) => {
    const { alwaysLoad, ...rest } = mount;
    const env = Object.entries(rest.env ?? {});
    return {
      name: server, command: rest.command, args: rest.args,
      env: server === "agents" ? env.filter(([key]) => key !== "OMB_AGENTS_DEFER_TOOLS") : env,
      ...(server === "agents" || alwaysLoad === undefined ? {} : { alwaysLoad }),
    };
  });

  const source = upstreamPath(".");
  const realSource = await realpath(source);
  const tokens = Object.values(mcp.mcpServers).flatMap((mount) => Object.entries(mount.env ?? {}))
    .filter(([key]) => /TOKEN/.test(key)).map(([key, value]) => [value, `<${key.toLowerCase()}>`]);
  const replacements = [
    [known.realData, "<data:real>"], [known.dataDir, "<data>"], [realSource, "<source:real>"], [source, "<source>"],
    [known.realLogs, "<logs>"], [known.logs, "<logs>"], [fakeCli, "<fake cli>"], [process.execPath, "<node>"],
    [dirname(process.execPath), "<node dir>"], [`127.0.0.1:${known.port}`, "127.0.0.1:<port>"],
    [digest(known.botId, known.threadId), digest("<bot id>", "<thread id>")],
    [known.botId, "<bot id>"], [known.threadId, "<thread id>"], ...known.others.map((id, index) => [id, `<other id ${index + 1}>`]), [sessionId, sessionOf(sessionId)],
    [privateDir.slice(privateDir.lastIndexOf("/") + 1), "omb-claude-<private>"], [env.OMB_ENGINE_TAG, "<engine tag>"],
    [initialize.request_id, "<request id>"], ...tokens,
  ];
  const normalize = (value) => {
    let text = JSON.stringify(value);
    for (const [from, to] of replacements) text = text.split(JSON.stringify(from).slice(1, -1)).join(JSON.stringify(to).slice(1, -1));
    text = text.replace(/Current time when this message was sent: [^\\]*?\./g, "Current time when this message was sent: <time>.");
    const out = JSON.parse(text);
    for (const [key, port] of [["OMB_PORT", known.port], ["OMB_WEBHOOK_PORT", known.port + 1]]) {
      for (const record of [out?.invocation?.env, out?.inputs?.hostEnv]) if (record?.[key] === String(port)) record[key] = `<${key.toLowerCase()}>`;
    }
    return out;
  };
  return normalize({
    purpose: "The production Claude Code invocation pinned Node makes for one plain Ask turn through @anthropic-ai/claude-agent-sdk 0.3.321",
    referenceRevision: (await readFile(new URL("upstream.lock", import.meta.url), "utf8")).trim(),
    scenario: name,
    inputs: {
      dataDir: known.dataDir,
      cli: fakeCli,
      cliVersion: "2.1.232",
      cliHelpListsAutocompact: true,
      hostEnv: sorted(hostEnv),
      cwd: dump.cwd,
      botId: known.botId,
      threadId: known.threadId,
      session: argv.includes("--resume") ? { resume: sessionId } : { new: sessionId },
      model: flag("--model"),
      effort: argv.includes("--effort") ? flag("--effort") : null,
      approvalMode: "ask",
      systemStable: initialize.request.appendSystemPrompt,
      systemVolatile: content.slice(VOLATILE_PREFIX.length, volatileEnd),
      text: content.slice(volatileEnd + VOLATILE_SUFFIX.length),
      mounts,
      hook: { url: env.OMB_HOOK_URL, node: process.execPath, helper: join(realSource, "server", "hooks", "omb-hook.ts") },
      engineTag: env.OMB_ENGINE_TAG,
      privateDir,
      requestId: initialize.request_id,
      promptFiles: known.inputs,
    },
    invocation: {
      program: launch.script,
      args: argv,
      cwd: dump.cwd,
      env: sorted(env),
      files: [launch.settingsFile, launch.mcpConfigFile],
      stdin: frames,
    },
  });
}

const sessions = new Map();
const sessionOf = (id) => {
  if (!sessions.has(id)) sessions.set(id, `<session ${sessions.size + 1}>`);
  return sessions.get(id);
};
await mkdir(output, { recursive: true });
for (const [name, scenario] of Object.entries(scenarios)) {
  await writeFile(join(output, `${name}.json`), JSON.stringify(await golden(name, scenario, sessionOf), null, 2) + "\n");
}
console.log(JSON.stringify({ written: Object.keys(scenarios).map((name) => join(output, `${name}.json`)) }));
