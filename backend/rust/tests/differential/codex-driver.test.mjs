// Plays the same scenario through pinned Node's Codex driver and the Rust driver (examples/codex_driver.rs) against the same
// fake app-server, and compares what the fake received (argv, environment, JSON-RPC calls), the events emitted in order,
// and the receipt the driver left on disk.
import assert from "node:assert/strict";
import { existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { basePath as baseEnvPath, cleanup, play } from "./codex-driver-rig.mjs";

const turn = { threadId: "t1", text: "hello", model: "gpt-fake-default", approvalMode: "ask", system: "You are a test bot." };

/** Values that differ per run: ids, times, the temp root and the fake's process ids. */
function normalizer(result) {
  const requests = new Map();
  const text = (value) =>
    value
      .replaceAll(result.root, "<root>")
      .replaceAll(result.turnId, "<turn>")
      .replace(/codex-thread-\d+-/g, "codex-thread-<pid>-")
      .replace(/omb-codex-(?:node|rust)-\w+/g, "<root>");
  const walk = (value) => {
    if (typeof value === "string") return text(value);
    if (Array.isArray(value)) return value.map(walk);
    if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([key, inner]) => [key, walk(inner)]));
    return value;
  };
  const event = (original) => {
    const out = walk(original);
    delete out.eventId;
    delete out.createdAt;
    if (out.type === "turn.retrying") {
      const base = [1000, 3000, 8000][out.attempt - 1];
      assert.ok(out.delayMs >= base * 0.75 - 1 && out.delayMs <= base * 1.25 + 1, `retry delay ${out.delayMs} outside +-25% of ${base}`);
      out.delayMs = "<jittered>";
    }
    if (typeof out.requestId === "string") {
      if (!requests.has(out.requestId)) requests.set(out.requestId, `<request-${requests.size + 1}>`);
      out.requestId = requests.get(out.requestId);
    }
    return out;
  };
  return { event, walk };
}

/** The fake logs every process's calls; the one that got turn/start is the turn's own (Node also starts a model-catalog process). */
function turnCalls(calls) {
  const owner = (calls.find((call) => call.method === "turn/start") ?? calls.find((call) => call.method === "config/read"))?.pid;
  return calls.filter((call) => call.pid === owner).map((call) => ({ method: call.method, params: call.params }));
}

function receipts(root) {
  const dir = join(root, "data", "codex-instructions");
  if (!existsSync(dir)) return [];
  // File names hash the native thread id, which differs per run, so order by content. Key order is not part of a receipt.
  const sorted = (record) => Object.fromEntries(Object.entries(record).sort(([a], [b]) => a.localeCompare(b)));
  return readdirSync(dir)
    .map((name) => JSON.stringify(sorted(JSON.parse(readFileSync(join(dir, name), "utf8")))))
    .sort()
    .map((text) => JSON.parse(text));
}

function view(result) {
  const { event, walk } = normalizer(result);
  const dump = result.dump ?? {};
  return {
    events: result.events.map(event),
    responses: walk(result.responses ?? []).map((response) => ({ ...response, requestId: undefined })),
    error: result.error,
    argv: dump.argv,
    // What the client answered the app-server's last request with.
    decision: walk(dump.decision),
    env: dump.env && walk(Object.fromEntries(Object.entries(dump.env).sort())),
    calls: walk(turnCalls(result.calls)),
    receipts: walk(receipts(result.root)),
  };
}

async function both(scenario) {
  const node = await play("node", scenario);
  // The server computes the augmented PATH from the machine; the driver only passes on what it is given.
  const augmentedPath = node.dump?.env?.PATH;
  if (augmentedPath !== undefined) assert.ok(augmentedPath.startsWith(baseEnvPath), `Node's PATH ${augmentedPath} extends ${baseEnvPath}`);
  const rust = await play("rust", { ...scenario, augmentedPath });
  try {
    return { node: view(node), rust: view(rust) };
  } finally {
    cleanup(node);
    cleanup(rust);
  }
}

const scenarios = {
  happy: {},
  stream: { fake: { FAKE_CODEX_MODE: "stream" } },
  resume: { fake: { FAKE_CODEX_MODE: "resume" }, turn: { resumeCursor: "codex-thread-resume" } },
  "approval allow": {
    fake: { FAKE_CODEX_MODE: "approval" },
    reactions: [{ when: { type: "request.opened" }, do: "respond", decision: { behavior: "allow" } }],
  },
  "approval deny": {
    fake: { FAKE_CODEX_MODE: "approval" },
    reactions: [{ when: { type: "request.opened" }, do: "respond", decision: { behavior: "deny", message: "no" } }],
  },
  "approval allow (current method)": {
    fake: { FAKE_CODEX_MODE: "approval", FAKE_CODEX_APPROVAL_REQUEST: JSON.stringify({ method: "item/commandExecution/requestApproval", params: { command: "rm -rf scratch", cwd: "/tmp" } }) },
    reactions: [{ when: { type: "request.opened" }, do: "respond", decision: { behavior: "allow" } }],
  },
  "approval deny (current method)": {
    fake: { FAKE_CODEX_MODE: "approval", FAKE_CODEX_APPROVAL_REQUEST: JSON.stringify({ method: "item/commandExecution/requestApproval", params: { command: "rm -rf scratch", cwd: "/tmp" } }) },
    reactions: [{ when: { type: "request.opened" }, do: "respond", decision: { behavior: "deny" } }],
  },
  "full access": { fullAuto: true, turn: { approvalMode: "full" } },
  "unauthorized": { fake: { FAKE_CODEX_MODE: "unauthorized" } },
  "usage limit": { fake: { FAKE_CODEX_MODE: "usage-limit" }, hostEnv: { TZ: "America/New_York" } },
  "legacy error": { fake: { FAKE_CODEX_MODE: "legacy-error" } },
  "logged out": { fake: { FAKE_CODEX_MODE: "logged-out" } },
  "early tool error": { fake: { FAKE_CODEX_MODE: "early-tool-error" } },
  "retry then complete": { fake: { FAKE_CODEX_LAUNCH_CRASHES: "1", FAKE_CODEX_RETRY_SCALE: "0.001" } },
  question: {
    fake: { FAKE_CODEX_MODE: "question" },
    reactions: [{ when: { type: "request.opened" }, do: "respond", decision: { behavior: "answer", message: "Yes" } }],
  },
  "multi question": {
    fake: { FAKE_CODEX_MODE: "multi-question" },
    reactions: [{ when: { type: "request.opened" }, do: "respond", decision: { behavior: "answer", message: "Ship today?: No\nWho reviews?: Lin" } }],
  },
  "question denied": {
    fake: { FAKE_CODEX_MODE: "question" },
    reactions: [{ when: { type: "request.opened" }, do: "respond", decision: { behavior: "deny" } }],
  },
  "mixed question": {
    fake: { FAKE_CODEX_MODE: "mixed-question" },
    reactions: [{ when: { type: "request.opened" }, do: "respond", decision: { behavior: "answer", message: "Lin" } }],
  },
  "empty question": { fake: { FAKE_CODEX_MODE: "empty-question" } },
  "malformed question": { fake: { FAKE_CODEX_MODE: "malformed-question" } },
  "permissions approval": {
    fake: { FAKE_CODEX_MODE: "permissions-approval" },
    reactions: [{ when: { type: "request.opened" }, do: "respond", decision: { behavior: "allow" } }],
  },
  "late request": { fake: { FAKE_CODEX_MODE: "late-request" } },
  "launch killed": { fake: { FAKE_CODEX_LAUNCH_KILLS: "1", FAKE_CODEX_RETRY_SCALE: "0.001" } },
  "launch silent": { fake: { FAKE_CODEX_LAUNCH_SILENT: "1", FAKE_CODEX_RETRY_SCALE: "0.001" } },
  "retry exhausted": { fake: { FAKE_CODEX_LAUNCH_CRASHES: "9", FAKE_CODEX_RETRY_SCALE: "0.001" } },
  "turn killed": { fake: { FAKE_CODEX_DIE_ON_TURN: "1" } },
  "safety completion": { fake: { FAKE_CODEX_MODE: "safety-completion" } },
  "safety notification": { fake: { FAKE_CODEX_MODE: "safety-notification" } },
  "signin refused": { fake: { FAKE_CODEX_MODE: "signin-refused", FAKE_CODEX_RETRY_SCALE: "0.001" } },
  "missing bearer": { fake: { FAKE_CODEX_MISSING_BEARER: "1", FAKE_CODEX_RETRY_SCALE: "0.001" } },
  "config error": { fake: { FAKE_CODEX_MODE: "config-read-error" } },
  "invalid encrypted": { fake: { FAKE_CODEX_MODE: "invalid-encrypted-content" }, turn: { resumeCursor: "codex-thread-old" } },
  "resume archived": { fake: { FAKE_CODEX_MODE: "resume", FAKE_CODEX_ARCHIVED: "1" }, turn: { resumeCursor: "codex-thread-old" } },
  interrupt: {
    gated: true,
    reactions: [{ when: { type: "item.started", itemType: "tool" }, do: "interrupt" }],
  },
  "interrupt ignored": {
    gated: true,
    fake: { FAKE_CODEX_INTERRUPT_SILENT: "1", FAKE_CODEX_INTERRUPT_GRACE_MS: "100" },
    reactions: [{ when: { type: "item.started", itemType: "tool" }, do: "interrupt" }],
  },
  steer: {
    gated: true,
    reactions: [{ when: { type: "item.started", itemType: "tool" }, do: "steer", text: "also this", release: true }],
  },
  "steer hangs": {
    gated: true,
    fake: { FAKE_CODEX_STEER_HANG: "1", FAKE_CODEX_STEER_TIMEOUT_MS: "200" },
    reactions: [{ when: { type: "item.started", itemType: "tool" }, do: "steer", text: "also this", release: true }],
  },
  "async question": { fake: { FAKE_CODEX_MODE: "async-question" } },
  "safety block": { fake: { FAKE_CODEX_MODE: "safety-rpc" } },
  "start error": { fake: { FAKE_CODEX_START_ERROR: JSON.stringify({ code: -32603, message: "503: unavailable" }), FAKE_CODEX_RETRY_SCALE: "0.001" } },
};

/** What both drivers produced (the two are equal here), with what names this machine left out. */
function writeEvidence(dir, name, compared) {
  const scrubbed = structuredClone(compared);
  if (scrubbed.env) {
    scrubbed.env.PATH = "<path>";
    scrubbed.env.OMB_VERIFY_UPSTREAM_SOURCE = "<upstream source>";
    delete scrubbed.env.__CF_USER_TEXT_ENCODING;
  }
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, `${name.replaceAll(/[^a-z0-9]+/gi, "-").toLowerCase()}.json`), `${JSON.stringify(scrubbed, null, 2)}\n`);
}

const only = process.env.CODEX_DRIVER_ONLY;
for (const [name, scenario] of Object.entries(scenarios).filter(([name]) => !only || name === only)) {
  test(`codex driver: ${name} matches Node`, async () => {
    const { node, rust } = await both({ ...scenario, turn: { ...turn, ...scenario.turn } });
    assert.deepEqual(rust, node);
    if (process.env.CODEX_DRIVER_EVIDENCE) writeEvidence(process.env.CODEX_DRIVER_EVIDENCE, name, rust);
  });
}
