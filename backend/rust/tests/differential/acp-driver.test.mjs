// Plays the same scenario through pinned Node's ACP drivers and the Rust driver (examples/acp_driver.rs) against pinned
// Node's fake agent (server/testing/fake-acp-cli.ts), and compares the events emitted in order, the methods and prompt
// the agent received, its arguments, and which credentials its environment holds.
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { upstreamPath } from "../../../../verification/upstream-source.mjs";

const run = promisify(execFile);
const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const rustDriver = join(dirname(binary), "examples", "acp_driver");
const nodeHarness = fileURLToPath(new URL("./acp-driver-node.mjs", import.meta.url));
const basePath = [dirname(process.execPath), "/usr/bin", "/bin"].join(":");

const ENGINES = ["clineAgent", "commandCodeAgent", "copilotAgent", "customAcp", "devinAgent", "droidAgent", "geminiAgent",
  "grokAgent", "hermesAgent", "kimiAgent", "kiroAgent", "minimaxCodeAgent", "mistralVibeAgent", "ompAgent", "opencodeGo",
  "qoderAgent", "qwenAgent"];

/** Credential names set on the server: values are made at run time and say nothing. */
const SECRETS = ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "XAI_API_KEY", "GEMINI_API_KEY", "FACTORY_API_KEY", "MISTRAL_API_KEY",
  "COMPOSIO_API_KEY", "OMB_LICENSE_KEY", "OMB_CLOUD_AI_TOKEN", "COPILOT_ALLOW_ALL"];

const lines = (path) => (existsSync(path) ? readFileSync(path, "utf8").split("\n").filter(Boolean).map((line) => JSON.parse(line)) : []);

async function play(side, scenario) {
  const root = realpathSync(mkdtempSync(join(tmpdir(), `omb-acp-${side}-`)));
  for (const dir of ["home", "data", "work"]) mkdirSync(join(root, dir), { recursive: true });
  const fake = upstreamPath(`server/testing/fake-${scenario.engine === "pi" ? "pi" : "acp"}-cli.ts`);
  chmodSync(fake, 0o755);
  const dump = join(root, "dump.json");
  const rpc = join(root, "rpc.jsonl");
  const env = {
    PATH: basePath,
    HOME: join(root, "home"),
    OMB_DATA_DIR: join(root, "data"),
    OMB_APP_VERSION: "0.0.0",
    NODE_ENV: "production",
    FAKE_ACP_DUMP: dump,
    FAKE_ACP_RPC_APPEND_FILE: rpc,
    FAKE_PI_DUMP: join(root, "pi-dump.jsonl"),
    ...Object.fromEntries(SECRETS.map((name) => [name, `value-of-${name.toLowerCase()}`])),
    CLINE_API_KEY: "value-of-cline",
    ...(process.env.OMB_VERIFY_UPSTREAM_SOURCE ? { OMB_VERIFY_UPSTREAM_SOURCE: process.env.OMB_VERIFY_UPSTREAM_SOURCE } : {}),
    ...scenario.fake,
  };
  const input = {
    instanceId: "acp-test",
    cli: fake,
    piExtension: upstreamPath("server/drivers/pi-mcp-extension.ts"),
    ...scenario,
    turn: { threadId: "t1", text: "hello", approvalMode: "ask", system: "You are a test bot.", cwd: join(root, "work"), ...scenario.turn },
  };
  const file = join(root, "scenario.json");
  writeFileSync(file, JSON.stringify(input));
  const [command, args] = side === "node" ? [process.execPath, [nodeHarness, file]] : [rustDriver, [file]];
  const { stdout } = await run(command, args, { env, maxBuffer: 64 * 1024 * 1024, timeout: 60_000 });
  const output = JSON.parse(stdout);
  const calls = lines(rpc);
  const turnPid = calls.find((call) => call.method === "session/prompt")?.pid;
  const dumped = existsSync(dump) ? JSON.parse(readFileSync(dump, "utf8")) : null;
  const result = { ...output, root, methods: calls.filter((call) => call.pid === turnPid).map((call) => call.method), dumped };
  rmSync(root, { recursive: true, force: true });
  return result;
}

function view(result) {
  const requests = new Map();
  const walk = (value) => {
    if (typeof value === "string") return value.replaceAll(result.root, "<root>").replace(/omb-acp-(?:node|rust)-\w+/g, "<root>");
    if (Array.isArray(value)) return value.map(walk);
    if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([key, inner]) => [key, walk(inner)]));
    return value;
  };
  const events = (result.events ?? []).map((original) => {
    const event = walk(original);
    for (const key of ["eventId", "createdAt", "turnId", "providerInstanceId"]) delete event[key];
    if (event.requestId) {
      if (!requests.has(event.requestId)) requests.set(event.requestId, `<request-${requests.size + 1}>`);
      event.requestId = requests.get(event.requestId);
    }
    return event;
  });
  const env = result.dumped?.env ?? {};
  return {
    events,
    responses: (result.responses ?? []).map((response) => response.outcome),
    error: result.error,
    methods: result.methods,
    argv: walk(result.dumped?.argv),
    credentials: Object.keys(env).filter((name) => /KEY|TOKEN|SECRET|ALLOW_ALL/.test(name)).sort(),
  };
}

const respond = (behavior) => [{ when: { type: "request.opened" }, do: "respond", decision: { behavior } }];
const SCENARIOS = {
  "one turn": {},
  "a command allowed": { fake: { FAKE_ACP_MODE: "permission" }, reactions: respond("allow") },
  "a command denied": { fake: { FAKE_ACP_MODE: "permission" }, reactions: respond("deny") },
  "an empty reply": { fake: { FAKE_ACP_MODE: "empty-reply" } },
  "the agent exits early": { fake: { FAKE_ACP_MODE: "exit-early" } },
  "the prompt fails": { fake: { FAKE_ACP_RPC_FAILURE_METHOD: "session/prompt", FAKE_ACP_MODE: "fail-after-text" } },
  "stopped": { fake: { FAKE_ACP_MODE: "hang" }, reactions: [{ when: { type: "content.delta" }, do: "interrupt" }] },
  "resumed": { turn: { resumeCursor: "earlier", recoveryText: "the conversation so far" } },
};

for (const engine of ENGINES) {
  for (const [name, scenario] of Object.entries(SCENARIOS)) {
    test(`${engine}: ${name}`, async () => {
      const node = view(await play("node", { engine, ...scenario }));
      const rust = view(await play("rust", { engine, ...scenario }));
      assert.deepEqual(rust, node);
    });
  }
}

const PI_SCENARIOS = {
  "one turn": {},
  "a confirmation allowed": { fake: { FAKE_PI_MODE: "permission" }, reactions: respond("allow") },
  "a confirmation denied": { fake: { FAKE_PI_MODE: "permission" }, reactions: respond("deny") },
  "a tool runs": { fake: { FAKE_PI_MODE: "tooluse", FAKE_PI_TOOLS: JSON.stringify([{ name: "bash", args: { command: "ls" }, result: "a" }]) } },
  "the run fails": { fake: { FAKE_PI_MODE: "turn-error" } },
  "the agent exits early": { fake: { FAKE_PI_MODE: "exit-early" } },
  "the prompt is refused": { fake: { FAKE_PI_MODE: "prompt-reject" } },
};

for (const [name, scenario] of Object.entries(PI_SCENARIOS)) {
  test(`pi: ${name}`, async () => {
    const node = view(await play("node", { engine: "pi", ...scenario }));
    const rust = view(await play("rust", { engine: "pi", ...scenario }));
    // The fake of Pi records its arguments on its own, not in the ACP fake's files.
    assert.deepEqual(rust.events, node.events);
    assert.deepEqual(rust.responses, node.responses);
  });
}
