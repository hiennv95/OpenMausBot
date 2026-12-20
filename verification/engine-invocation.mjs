import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { createServer } from "node:net";
import { mkdirSync, writeFileSync } from "node:fs";
import { mkdir, mkdtemp, readFile, readdir, readlink, realpath, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { copyVerificationWorkspace, launchVerificationServer, upstreamPath } from "./upstream-source.mjs";
import { verificationServerEnvironment } from "../scripts/control-omb.ts";
import { removeTempDir, waitForExit } from "../server/testing/cleanup.ts";

const run = promisify(execFile);
const reply = "Engine invocation fixture reply";
const phoneFixtures = process.env.OMB_PHONE_MCP_FIXTURES === "1";
const nativeToolsFixtures = process.env.OMB_NATIVE_TOOLS_FIXTURES === "1";
const userSkillFixtures = process.env.OMB_USER_SKILL_FIXTURES === "1";
const nativeSkillFixtures = process.env.OMB_NATIVE_SKILL_FIXTURES === "1";
const toolSearchFixture = process.env.OMB_TOOL_SEARCH_FIXTURE === "1";
const engine = { FAKE_CLAUDE_TOOL_CALLS: phoneFixtures ? JSON.stringify([{server:"phone",name:"status",input:{}}]) : "[]", FAKE_CLAUDE_REPLIES: JSON.stringify([reply]) };
const ownerHeader = "x-openmausbot-desktop-owner";
const fixtureBinary = process.env.OMB_RUST_CONTRACT_BIN
  ?? fileURLToPath(new URL("../backend/rust/target/contract-fixture/release/omb-backend", import.meta.url));
// OMB_RUST_DEFAULT_BIN switches the Rust side to the default build's opt-in dispatch, driving the fake CLI.
const defaultBinary = process.env.OMB_RUST_DEFAULT_BIN;
const output = process.argv[2];
assert.ok(output, "usage: engine-invocation.mjs <report.json>");

async function sendAndAwait(url, owner) {
  const headers = { "sec-fetch-site": "same-origin", [ownerHeader]: owner, "content-type": "application/json" };
  const snapshot = await (await fetch(`${url}/api/bots?messages=50`, { headers })).json();
  const bot = snapshot.bots[0];
  const sent = await fetch(`${url}/api/bots/${bot.id}/messages`, {
    method: "POST", headers: { ...headers, origin: url },
    body: JSON.stringify({ threadId: bot.threadId, text: "Describe the engine invocation", sendId: randomUUID() }),
  });
  assert.equal(sent.status, 202, await sent.text());
  let lastPage;
  for (let attempt = 0; attempt < 200; attempt++) {
    const page = await (await fetch(`${url}/api/threads/${bot.threadId}/messages`, { headers })).json();
    lastPage = page;
    if (JSON.stringify(page).includes(reply)) return bot;
    await delay(50);
  }
  assert.fail(`${url} never stored the engine reply: ${JSON.stringify(lastPage)}`);
}

function launches(text) {
  return text.trim().split("\n").filter(Boolean).map((line) => JSON.parse(line).argv);
}

function turnProcess(all) {
  const streaming = all.filter((argv) => argv.join(" ").includes("--input-format stream-json") && !argv.includes("--no-session-persistence"));
  assert.equal(streaming.length, 1, `expected one stream-json turn process, saw ${JSON.stringify(all)}`);
  return streaming[0];
}

function flags(argv) {
  const parsed = {};
  for (let index = 0; index < argv.length; index++) {
    if (!argv[index].startsWith("--")) continue;
    const value = argv[index + 1] && !argv[index + 1].startsWith("--") ? argv[++index] : true;
    parsed[argv[index - (value === true ? 0 : 1)]] = value;
  }
  return parsed;
}

const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";

async function fakeCli(root, launchLog, dump, extraEnv = {}) {
  const cli = join(root, "fake-claude");
  await writeFile(cli, [
    "#!/bin/sh",
    ...Object.entries({ ...engine, ...extraEnv, FAKE_CLAUDE_LAUNCHES: launchLog, FAKE_CLAUDE_DUMP: dump })
      .map(([key, value]) => `export ${key}=${quote(value)}`),
    `exec ${quote(process.execPath)} ${quote(upstreamPath("server/testing/fake-claude-cli.ts"))} "$@"`,
    "",
  ].join("\n"), { mode: 0o700 });
  return cli;
}

async function comparable(dump, dataDir) {
  let text = JSON.stringify(dump);
  const resolved = await realpath(dataDir);
  const locations = String(dump.systemPrompt ?? "").match(/File locations for this bot \(absolute paths\): ([^\n]*)/)?.[1] ?? "";
  const resolvedPathLeaks = resolved !== dataDir && locations.includes(resolved);
  const promptLead = String(JSON.stringify(dump.prompt ?? "").match(/Current time when this message was sent: [^\\]*/)?.[0] ?? "").replace(/\d{4}-\d\d-\d\d \d\d:\d\d/, "<date/time>");
  for (const path of [resolved, dataDir]) text = text.split(path).join("<data>");
  text = text.replace(/hook-tokens\/[0-9a-f]{24}\/token/g, "hook-tokens/<id>/token");
  const { env, mcpConfig, settings, systemPrompt } = JSON.parse(text);
  return {
    resolvedPathLeaks,
    promptLead,
    envKeys: Object.keys(env).filter((key) => !key.startsWith("FAKE_CLAUDE")).sort(),
    env: Object.fromEntries(Object.entries(env).filter(([key]) => !key.startsWith("FAKE_CLAUDE"))),
    mcpServers: Object.keys(mcpConfig?.mcpServers ?? {}).sort(),
    hookEvents: Object.keys(settings?.hooks ?? {}).sort(),
    toolSearch: settings?.env?.ENABLE_TOOL_SEARCH,
    agentsDeferTools: mcpConfig?.mcpServers?.agents?.env?.OMB_AGENTS_DEFER_TOOLS,
    systemPrompt: systemPrompt ?? "",
  };
}

const portKeys = new Set(["OMB_PORT", "OMB_WEBHOOK_PORT"]);
const shellWrapperKeys = new Set(["PWD", "SHLVL", "_"]);
const machineSpecific = new Set(["OMB_HOOK_URL", "OMB_MCP_CLOCK_DIR", "OMB_ENGINE_TAG"]);
const difference = (left, right) => left.filter((item) => !right.includes(item));

function seedNativeSkills(dir, bot) {
  for (const [id, files] of [
    [bot, {
      "native-skills.json": { off: ["z-own", "a-shared", "invalid*", "a-shared"] },
      "imported-skills.json": { off: ["m-imported", "a-shared"] },
      "imported-skills-removed.json": { removed: ["b-removed"] },
    }],
    ["unrelated-bot", { "native-skills.json": { off: ["other-bot-only"] } }],
  ]) {
    const state = join(dir, "skill-state", id);
    mkdirSync(state, { recursive: true });
    for (const [name, value] of Object.entries(files)) writeFileSync(join(state, name), JSON.stringify(value));
  }
}

function seedToolSearch(home) {
  const settings = join(home, ".claude");
  mkdirSync(settings, { recursive: true });
  writeFileSync(join(settings, "settings.json"), JSON.stringify({ env: { ENABLE_TOOL_SEARCH: "off" } }));
}

function seedUserSkills(dir) {
  const skill = join(dir, ".claude", "skills", "fixture-skill");
  mkdirSync(skill, { recursive: true });
  writeFileSync(join(skill, "SKILL.md"), "Personal skill fixture");
}

async function userSkillLaunch(argv, dir) {
  const addedDir = flags(argv)["--add-dir"];
  if (!addedDir) return null;
  const link = join(addedDir, ".claude", "skills");
  return {
    expectedPath: await realpath(addedDir) === await realpath(join(dir, "claude-user-skills")),
    linksFixtureHome: await realpath(await readlink(link)) === await realpath(join(dir, ".claude", "skills")),
    skill: await readFile(join(link, "fixture-skill", "SKILL.md"), "utf8"),
  };
}

const root = await mkdtemp(join(tmpdir(), "omb-engine-invocation-"));
const logs = await mkdtemp(join(tmpdir(), "omb-engine-invocation-logs-"));
try {
  await run(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, "seed-http", randomUUID()], {
    env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 120_000,
  });
  await writeFile(join(root, "environment-id"), randomUUID());
  const skillBot = nativeSkillFixtures ? JSON.parse(await readFile(join(root, "bots.json"), "utf8"))[0].id : null;

  const owner = randomBytes(32).toString("base64url");
  const nodeLaunches = join(logs, "node-launches.jsonl");
  const adb = join(root, "fixture-adb"), adbCalls = join(root, "adb-calls");
  if (phoneFixtures) await writeFile(adb, `#!/bin/sh\nprintf 'called\\n' >> ${quote(adbCalls)}\nprintf 'List of devices attached\\nfixture-usb device model:Fixture_Phone\\n'\n`, {mode:0o700});
  const instanceEnvironment = phoneFixtures ? {OMB_ADB_PATH:adb} : {};
  const nodePhoneDump = join(logs,"node-phone-dump.json");
  const nodePhoneCli = phoneFixtures ? await fakeCli(root,nodeLaunches,nodePhoneDump,instanceEnvironment) : undefined;
  const instanceTools = nativeToolsFixtures ? {tools:["Bash","Read"],disallowedTools:["WebFetch"]} : {};
  const node = await launchVerificationServer({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", ...engine, FAKE_CLAUDE_LAUNCHES: nodeLaunches,
  }, undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (config, dir) => {
    copyVerificationWorkspace(root, dir);
    if (skillBot) seedNativeSkills(dir, skillBot);
    if (toolSearchFixture) seedToolSearch(dir);
    if (userSkillFixtures) {
      seedUserSkills(dir);
      config.features = { ...config.features, claudeUserSkills: true };
    }
    Object.assign(config.instances.claude.config, instanceTools);
    if (phoneFixtures) config.instances.claude.config.cli = nodePhoneCli;
  });
  let nodeDump, nodeCompared, nodeUserSkill;
  try {
    await sendAndAwait(node.info.url, owner);
    nodeDump = JSON.parse(await readFile(phoneFixtures ? nodePhoneDump : join(node.info.dataDir, "fake-claude-dump.json"), "utf8"));
    if (userSkillFixtures) nodeUserSkill = await userSkillLaunch(turnProcess(launches(await readFile(nodeLaunches, "utf8"))), node.info.dataDir);
    if (defaultBinary) nodeCompared = await comparable(nodeDump, node.info.dataDir);
    if (phoneFixtures) assert.equal(await readFile(adbCalls,"utf8"),"called\n","Node invokes fixture adb through phone MCP");
  } finally {
    await node.close();
  }

  let rustArgv, rustDump, rustUserSkill;
  if (defaultBinary) {
    const rustRoot = await mkdtemp(join(tmpdir(), "omb-engine-invocation-rust-"));
    copyVerificationWorkspace(root, rustRoot);
    if (skillBot) seedNativeSkills(rustRoot, skillBot);
    if (toolSearchFixture) seedToolSearch(rustRoot);
    if (userSkillFixtures) seedUserSkills(rustRoot);
    await writeFile(join(rustRoot, "environment-id"), randomUUID());
    const launchLog = join(logs, "rust-launches.jsonl"), dump = join(logs, "rust-dump.json");
    const cli = await fakeCli(rustRoot, launchLog, dump, instanceEnvironment);
    await writeFile(join(rustRoot, "config.json"), JSON.stringify({
      ...(userSkillFixtures ? { features: { claudeUserSkills: true } } : {}),
      instances: { claude: { driver: "claudeAgent", config: { cli, ...instanceTools } } },
    }));
    const port = await new Promise((done) => {
      const probe = createServer().listen(0, "127.0.0.1", () => { const { port } = probe.address(); probe.close(() => done(port)); });
    });
    await mkdir(join(rustRoot, "tmp"));
    const hostEnv = verificationServerEnvironment({ OMB_VERIFY_LOOPBACK_ONLY: "1", OMB_DEV_TRUST_LOCAL_BROWSER: "0" }, rustRoot, port);
    const rust = spawn(defaultBinary, [], {
      env: { ...hostEnv, OMB_DESKTOP_PARENT: "1", OMB_CLAUDE_DISPATCH: "1" },
      stdio: ["pipe", "pipe", "inherit"],
    });
    rust.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
    const lines = createInterface({ input: rust.stdout });
    try {
      const [line] = await once(lines, "line", { signal: AbortSignal.timeout(10_000) });
      await sendAndAwait(line.split(" ").at(-1), owner);
      rustArgv = turnProcess(launches(await readFile(launchLog, "utf8")));
      if (userSkillFixtures) rustUserSkill = await userSkillLaunch(rustArgv, rustRoot);
      rustDump = await comparable(JSON.parse(await readFile(dump, "utf8")), rustRoot);
      if (phoneFixtures) assert.equal(await readFile(adbCalls,"utf8"),"called\ncalled\n","Rust invokes fixture adb through phone MCP");
    } finally {
      lines.close();
      await waitForExit(rust, { signal: "SIGTERM" });
      await removeTempDir(rustRoot);
    }
  } else {
    const rustRoot = await mkdtemp(join(tmpdir(), "omb-engine-invocation-rust-"));
    copyVerificationWorkspace(root, rustRoot);
    await writeFile(join(rustRoot, "environment-id"), randomUUID());
    const rust = spawn(fixtureBinary, [], {
      env: { OMB_DESKTOP_PARENT: "1", OMB_DATA_DIR: rustRoot, OMB_CONTRACT_TASK_WRITES: "1", OMB_CONTRACT_ENGINE_NODE: process.execPath, ...engine },
      stdio: ["pipe", "pipe", "inherit"],
    });
    rust.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
    const lines = createInterface({ input: rust.stdout });
    try {
      const [line] = await once(lines, "line", { signal: AbortSignal.timeout(10_000) });
      await sendAndAwait(line.split(" ").at(-1), owner);
      const found = [];
      const walk = async (dir) => {
        for (const entry of await readdir(dir, { withFileTypes: true })) {
          const path = join(dir, entry.name);
          if (entry.isDirectory()) await walk(path);
          else if (entry.name === "fixture-engine-launches.jsonl") found.push(path);
        }
      };
      await walk(rustRoot);
      assert.equal(found.length, 1, "the Rust fixture records one launch log");
      rustArgv = turnProcess(launches(await readFile(found[0], "utf8")));
    } finally {
      lines.close();
      await waitForExit(rust, { signal: "SIGTERM" });
      await removeTempDir(rustRoot);
    }

  }

  const nodeAll = launches(await readFile(nodeLaunches, "utf8"));
  const nodeArgv = turnProcess(nodeAll);
  const nodeFlags = flags(nodeArgv), rustFlags = flags(rustArgv);
  const envKeys = Object.keys(nodeDump.env).filter((key) => !key.startsWith("FAKE_CLAUDE")).sort();
  const report = {
    purpose: "Golden Claude engine invocation from pinned Node through the Claude Agent SDK, compared with the Rust contract fixture",
    referenceRevision: (await readFile(new URL("upstream.lock", import.meta.url), "utf8")).trim(),
    node: {
      flags: Object.keys(nodeFlags).sort(),
      flagValues: Object.fromEntries(Object.entries(nodeFlags).map(([key, value]) =>
        [key, typeof value === "string" && value.includes(node.info.dataDir) ? "<data dir path>" : value])),
      envKeys,
      systemPromptBytes: Buffer.byteLength(nodeDump.systemPrompt ?? ""),
      mcpServers: Object.keys(nodeDump.mcpConfig?.mcpServers ?? {}).sort(),
      cwdInsideDataDir: typeof nodeDump.cwd === "string" && nodeDump.cwd.startsWith(node.info.dataDir),
    },
    nodeOtherLaunches: nodeAll.filter((argv) => argv !== nodeArgv).map((argv) => Object.keys(flags(argv)).sort()),
    rustFixture: { flags: Object.keys(rustFlags).sort() },
    missingInRust: Object.keys(nodeFlags).filter((flag) => !(flag in rustFlags)).sort(),
    extraInRust: Object.keys(rustFlags).filter((flag) => !(flag in nodeFlags)).sort(),
  };
  if (defaultBinary) {
    const left = nodeCompared.systemPrompt, right = rustDump.systemPrompt;
    let first = 0;
    while (first < left.length && left[first] === right[first]) first++;
    await writeFile(`${output}.node-prompt.txt`, left);
    await writeFile(`${output}.rust-prompt.txt`, right);
    report.purpose = "Pinned Node's Claude invocation compared with the default Rust build's opt-in dispatch";
    delete report.rustFixture;
    report.rustDefault = {
      flags: Object.keys(rustFlags).sort(),
      missingEnvKeys: difference(nodeCompared.envKeys, rustDump.envKeys),
      extraEnvKeys: difference(rustDump.envKeys, nodeCompared.envKeys),
      envValueDifferences: Object.fromEntries(nodeCompared.envKeys.filter((key) => key in rustDump.env && !portKeys.has(key) && nodeCompared.env[key] !== rustDump.env[key])
        .map((key) => [key, { node: nodeCompared.env[key], rust: rustDump.env[key] }])),
      mcpServers: rustDump.mcpServers,
      missingMcpServers: difference(nodeCompared.mcpServers, rustDump.mcpServers),
      nodeHookEvents: nodeCompared.hookEvents,
      hookEvents: rustDump.hookEvents,
      nodeSystemPromptBytes: Buffer.byteLength(nodeCompared.systemPrompt),
      systemPromptBytes: Buffer.byteLength(rustDump.systemPrompt),
      promptLead: { node: nodeCompared.promptLead, rust: rustDump.promptLead },
      systemPromptEqual: nodeCompared.systemPrompt === rustDump.systemPrompt,
      systemPromptFirstDifference: left === right ? null : { offset: first, node: left.slice(Math.max(0, first - 60), first + 140), rust: right.slice(Math.max(0, first - 60), first + 140) },
    };
  }
  await writeFile(output, JSON.stringify(report, null, 2) + "\n");
  if (defaultBinary && process.env.OMB_ROUND2_FIXTURES === "1") {
    const failures = [];
    if (rustDump.resolvedPathLeaks) failures.push("Rust names the data directory's resolved path where Node names the configured one");
    if (!nodeCompared.promptLead.startsWith("Current time when this message was sent: ")) failures.push("pinned Node no longer carries the time line");
    if (rustDump.promptLead !== nodeCompared.promptLead) failures.push(`time line: Node "${nodeCompared.promptLead}", Rust "${rustDump.promptLead}"`);
    assert.deepEqual(failures, [], "round 2 fixtures");
  }
  if (defaultBinary) {
    const { missingEnvKeys, extraEnvKeys, envValueDifferences } = report.rustDefault;
    if (toolSearchFixture) {
      assert.equal(nodeCompared.toolSearch, "off", "Node honors the fixture home's tool search opt-out");
      assert.equal(rustDump.toolSearch, nodeCompared.toolSearch, "Claude tool search setting matches Node");
      assert.equal(nodeCompared.agentsDeferTools, undefined, "Node sends agents tools eagerly");
      assert.equal(rustDump.agentsDeferTools, nodeCompared.agentsDeferTools, "agents tool loading matches Node");
    }
    if (userSkillFixtures) {
      assert.deepEqual(nodeUserSkill, { expectedPath: true, linksFixtureHome: true, skill: "Personal skill fixture" });
      assert.deepEqual(rustUserSkill, nodeUserSkill, "personal skill directory matches pinned Node");
    }
    if (nativeSkillFixtures) {
      const skills = (options) => String(options["--disallowedTools"] ?? "").match(/Skill\([^)]+\)/g) ?? [];
      assert.deepEqual(skills(nodeFlags), ["Skill(a-shared)", "Skill(b-removed)", "Skill(m-imported)", "Skill(z-own)"]);
      assert.deepEqual(skills(rustFlags), skills(nodeFlags), "per-bot native skill switches match Node");
    }
    assert.equal(rustFlags["--tools"],nodeFlags["--tools"],"native tools match Node");
    assert.equal(rustFlags["--disallowedTools"],nodeFlags["--disallowedTools"],"disallowed tools match Node");
    if (phoneFixtures) {
      assert.ok(nodeCompared.mcpServers.includes("phone"), "Node desktop mounts phone");
      assert.ok(rustDump.mcpServers.includes("phone"), "Rust desktop mounts phone");
    }
    assert.deepEqual(missingEnvKeys, [], "Claude environment keys Node sets and Rust lacks");
    assert.deepEqual(extraEnvKeys.filter((key) => !shellWrapperKeys.has(key)), [], "Claude environment keys Rust sets and Node lacks");
    assert.deepEqual(Object.keys(envValueDifferences).filter((key) => !machineSpecific.has(key)), [], "Claude environment values that differ");
  }
  console.log(JSON.stringify({ missingInRust: report.missingInRust, extraInRust: report.extraInRust, mcpServers: report.node.mcpServers, rustDefault: report.rustDefault }));
} finally {
  await removeTempDir(root);
  await removeTempDir(logs);
}
