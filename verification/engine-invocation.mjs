import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdtemp, readFile, readdir, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { copyVerificationWorkspace, launchVerificationServer, upstreamPath } from "./upstream-source.mjs";
import { removeTempDir, waitForExit } from "../server/testing/cleanup.ts";

const run = promisify(execFile);
const reply = "Engine invocation fixture reply";
const engine = { FAKE_CLAUDE_TOOL_CALLS: "[]", FAKE_CLAUDE_REPLIES: JSON.stringify([reply]) };
const ownerHeader = "x-openmausbot-desktop-owner";
const fixtureBinary = process.env.OMB_RUST_CONTRACT_BIN
  ?? fileURLToPath(new URL("../backend/rust/target/contract-fixture/release/omb-backend", import.meta.url));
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
  for (let attempt = 0; attempt < 200; attempt++) {
    const page = await (await fetch(`${url}/api/threads/${bot.threadId}/messages`, { headers })).json();
    if (JSON.stringify(page).includes(reply)) return bot;
    await delay(50);
  }
  assert.fail(`${url} never stored the engine reply`);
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

const root = await mkdtemp(join(tmpdir(), "omb-engine-invocation-"));
const logs = await mkdtemp(join(tmpdir(), "omb-engine-invocation-logs-"));
try {
  await run(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, "seed-http", randomUUID()], {
    env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 15_000,
  });
  await writeFile(join(root, "environment-id"), randomUUID());

  const owner = randomBytes(32).toString("base64url");
  const nodeLaunches = join(logs, "node-launches.jsonl");
  const node = await launchVerificationServer({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", ...engine, FAKE_CLAUDE_LAUNCHES: nodeLaunches,
  }, undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (_config, dir) => copyVerificationWorkspace(root, dir));
  let nodeDump;
  try {
    await sendAndAwait(node.info.url, owner);
    nodeDump = JSON.parse(await readFile(join(node.info.dataDir, "fake-claude-dump.json"), "utf8"));
  } finally {
    await node.close();
  }

  const rustRoot = await mkdtemp(join(tmpdir(), "omb-engine-invocation-rust-"));
  copyVerificationWorkspace(root, rustRoot);
  await writeFile(join(rustRoot, "environment-id"), randomUUID());
  const rust = spawn(fixtureBinary, [], {
    env: { OMB_DESKTOP_PARENT: "1", OMB_DATA_DIR: rustRoot, OMB_CONTRACT_TASK_WRITES: "1", OMB_CONTRACT_ENGINE_NODE: process.execPath, ...engine },
    stdio: ["pipe", "pipe", "inherit"],
  });
  rust.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  const lines = createInterface({ input: rust.stdout });
  let rustArgv;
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
  await writeFile(output, JSON.stringify(report, null, 2) + "\n");
  console.log(JSON.stringify({ missingInRust: report.missingInRust, extraInRust: report.extraInRust, mcpServers: report.node.mcpServers }));
} finally {
  await removeTempDir(root);
  await removeTempDir(logs);
}
