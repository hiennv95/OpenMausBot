// Launcher for the three physical-device topologies in
// docs/verification/human-assisted-checks.md, each on an isolated temp
// workspace. Owner tokens reach child processes through stdin or the
// Electron-style private parentPort channel only: never argv, environment,
// files, or logs.
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { openSync, writeFileSync } from "node:fs";
import { mkdir, mkdtemp, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";
import { upstreamPath, importUpstream } from "./upstream-source.mjs";
import { removeTempDir, waitForExit } from "../server/testing/cleanup.ts";
import { freePortBlock } from "../server/testing/ports.ts";

export const TOPOLOGIES = ["a", "b", "c"];
const RUST_BIN = process.env.OMB_RUST_CONTRACT_BIN ??
  fileURLToPath(new URL("../backend/rust/target/contract-fixture/release/omb-backend", import.meta.url));
const ENGINE_REPLY = "hello from the fixture engine";

const token = () => randomBytes(32).toString("base64url");

// Frames a child reads from fd 0, delivered once as its private parent port,
// the way Electron posts while the server starts.
const parentPortShim = `data:text/javascript,${encodeURIComponent(`
  import { readFileSync } from "node:fs";
  const frames = JSON.parse(readFileSync(0, "utf8"));
  const listeners = [];
  let started = false;
  Object.defineProperty(process, "parentPort", {
    value: {
      on(event, listener) {
        if (event !== "message") return;
        listeners.push(listener);
        if (started) return;
        started = true;
        setImmediate(() => {
          const present = [...listeners];
          for (const data of frames) for (const hear of present) hear({ data });
        });
      },
      postMessage() {},
    },
  });
`)}`;

async function seedWorkspace(workspace) {
  await mkdir(join(workspace, "tmp"), { recursive: true });
  const seed = upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs");
  const title = randomUUID();
  const output = await new Promise((resolve, reject) => {
    execFile(process.execPath, [seed, workspace, "seed-http", title], {
      env: { ...process.env, HOME: workspace, OMB_DATA_DIR: workspace, OMB_THREAD_ROWS: "off" },
      timeout: 30_000,
    }, (error, stdout, stderr) => error ? reject(new Error(`seed failed: ${stderr || error.message}`)) : resolve(stdout));
  });
  JSON.parse(output.trim().split("\n").at(-1));
  await writeFile(join(workspace, "environment-id"), `${randomUUID()}\n`, { mode: 0o600 });
}

async function waitForHealth(url, timeoutMs = 30_000) {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    const response = await fetch(`${url}/api/health`, { signal: AbortSignal.timeout(2_000) }).catch(() => null);
    const body = await response?.json().catch(() => null);
    if (response?.ok && body?.app === "openmausbot" && Number.isInteger(body?.pid)) return body;
    if (Date.now() >= deadline) throw new Error(`backend at ${url} did not answer health`);
    await new Promise((resolve) => setTimeout(resolve, 150));
  }
}

function spawnPinnedNodeBackend({ workspace, port, owner, companionToken, logPath }) {
  // Mirrors verificationServerEnvironment/verificationServerArgs in the pinned
  // scripts/control-omb.ts without importing it: that module also pulls the
  // UI preview fixture, which needs dev dependencies the prod-only archive
  // install does not have. Owner tokens travel on stdin only.
  const serverRoot = upstreamPath(".");
  const fixtureTemp = join(workspace, "tmp");
  const childEnv = {
    HOME: workspace,
    USERPROFILE: workspace,
    APPDATA: join(workspace, "AppData", "Roaming"),
    LOCALAPPDATA: join(workspace, "AppData", "Local"),
    XDG_CONFIG_HOME: join(workspace, ".config"),
    XDG_CACHE_HOME: join(workspace, ".cache"),
    XDG_DATA_HOME: join(workspace, ".local", "share"),
    TEMP: fixtureTemp,
    TMP: fixtureTemp,
    TMPDIR: fixtureTemp,
    HERMES_HOME: join(workspace, ".hermes"),
    OMB_DATA_DIR: workspace,
    OMB_PORT: String(port),
    OMB_WEBHOOK_PORT: String(port + 1),
    FAKE_CLAUDE_MODE: "happy",
    FAKE_CLAUDE_TOOL_CALLS: "[]",
    FAKE_CLAUDE_REPLIES: JSON.stringify([ENGINE_REPLY]),
    FAKE_CLAUDE_DUMP: join(workspace, "fake-claude-dump.json"),
    PATH: dirname(process.execPath),
    OMB_TEST_SEALED_PATH: "1",
    OMB_DISABLE_ANNOUNCEMENTS: "1",
    OMB_DISABLE_MODEL_MANIFEST_FETCH: "1",
    OMB_BOTS_SAVE_CHECK: "1",
    OMB_THREAD_ROWS_CHECK: "1",
    OMB_VERIFY_LOOPBACK_ONLY: "1",
  };
  const args = [
    "--experimental-strip-types",
    "--require", join(serverRoot, "scripts", "testing", "bench-launch-block.cjs"),
    "--import", parentPortShim,
    join(serverRoot, "server", "index.ts"),
  ];
  const log = openSync(logPath, "a", 0o600);
  const child = spawn(process.execPath, args, {
    cwd: serverRoot, env: childEnv, stdio: ["pipe", log, log],
  });
  child.stdin.end(JSON.stringify([{ type: "openmausbot:desktop-mutation-token", token: owner, companionToken }]));
  return child;
}

function spawnRustBackend({ workspace, companionDir, port, owner, companionToken, logPath }) {
  const log = openSync(logPath, "a", 0o600);
  const child = spawn(RUST_BIN, [], {
    env: {
      PATH: process.env.PATH ?? "",
      OMB_DESKTOP_PARENT: "1",
      OMB_PORT: String(port),
      OMB_DATA_DIR: workspace,
      OMB_CONTRACT_TASK_WRITES: "1",
      ...(companionDir ? {
        OMB_CONTRACT_COMPANION_DIR: companionDir,
        OMB_COMPANION_NAME: "Direct fixture",
        OMB_APP_VERSION: "1.2.3-rc.1+fixture",
      } : {}),
      OMB_CONTRACT_ENGINE_NODE: process.execPath,
      OMB_CONTRACT_ENGINE_REPLY: ENGINE_REPLY,
    },
    stdio: ["pipe", log, log],
  });
  child.stdin.end(`${JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner, companionToken })}\n`);
  return child;
}

async function waitForRustReady(child, port, timeoutMs = 15_000) {
  void child;
  return waitForHealth(`http://127.0.0.1:${port}`, timeoutMs);
}

async function spawnNodeCompanion({ backendPort, devicePort, controlPort, companionToken, controlToken, directory }) {
  const { generateKeyPair } = await importUpstream("companion/src/e2e/noise.ts");
  const transportKey = generateKeyPair().privateKey.toString("base64url");
  const child = spawn(process.execPath, ["--import", parentPortShim, upstreamPath("companion/src/index.ts")], {
    env: {
      HOME: directory,
      USERPROFILE: directory,
      PATH: "",
      OMB_PORT: String(backendPort),
      OMB_COMPANION_DIR: directory,
      OMB_COMPANION_PORT: String(devicePort),
      OMB_CONTROL_PORT: String(controlPort),
      OMB_COMPANION_NAME: "Direct fixture",
      OMB_APP_VERSION: "1.2.3-rc.1+fixture",
      OMB_COMPANION_E2E: "1",
      OMB_COMPANION_BONJOUR: "0",
    },
    stdio: ["pipe", "pipe", "pipe"],
  });
  child.stdin.end(JSON.stringify([
    { type: "openmausbot:companion-mutation-token", token: companionToken, controlToken },
    { type: "openmausbot:companion-e2e", transportKey, relay: null },
  ]));
  child.stderr.resume();
  const control = (path, method = "GET", body) => fetch(`http://127.0.0.1:${controlPort}${path}`, {
    method,
    headers: {
      "x-openmausbot-control-token": controlToken,
      ...(body ? { "content-type": "application/json" } : {}),
    },
    body: body ? JSON.stringify(body) : undefined,
    signal: AbortSignal.timeout(5_000),
  });
  const deadline = Date.now() + 15_000;
  for (;;) {
    if (child.exitCode !== null || child.signalCode !== null) {
      throw new Error("Node Companion exited before readiness");
    }
    const state = await control("/state").catch(() => null);
    const current = await state?.json().catch(() => null);
    if (state?.ok && current?.e2e?.enabled) {
      const health = await fetch(`http://127.0.0.1:${devicePort}/api/health`).catch(() => null);
      const body = await health?.json().catch(() => null);
      if (health?.ok && body?.app === "openmausbot") break;
    }
    if (Date.now() >= deadline) throw new Error("Node Companion did not become ready");
    await new Promise((resolve) => setTimeout(resolve, 150));
  }
  return { child, control };
}

async function seedCompanionDir(directory) {
  const seed = upstreamPath("backend/rust/tests/fixtures/companion-direct.mjs");
  await mkdir(directory, { recursive: true });
  const output = await new Promise((resolve, reject) => {
    execFile(process.execPath, [seed, "seed-local"], {
      env: { ...process.env, HOME: directory, OMB_COMPANION_DIR: directory },
      timeout: 15_000,
    }, (error, stdout, stderr) => error ? reject(new Error(`companion seed failed: ${stderr || error.message}`)) : resolve(stdout));
  });
  return JSON.parse(output.trim().split("\n").at(-1));
}

// Start one topology on an isolated temp root. Returns handles the caller
// closes; tokens stay in memory and reach children through stdin or the
// private parent port only.
export async function launchTopology(kind, options = {}) {
  if (!TOPOLOGIES.includes(kind)) throw new Error(`unknown topology ${kind}: expected one of ${TOPOLOGIES.join(", ")}`);
  const root = await mkdtemp(join(tmpdir(), "omb-mobile-topo-"));
  const children = [];
  let closed = false;
  const close = async ({ keep = false } = {}) => {
    if (closed) return;
    closed = true;
    for (const child of children.reverse()) await waitForExit(child, { signal: "SIGTERM" });
    if (!keep) await removeTempDir(root);
  };
  try {
    const workspace = join(root, "workspace");
    await seedWorkspace(workspace);
    const companionDir = join(root, "companion");
    await mkdir(companionDir, { recursive: true });
    let seededCompanion = null;
    if (kind === "c") seededCompanion = await seedCompanionDir(companionDir);
    const owner = token();
    const companionToken = token();
    const controlToken = token();
    const base = options.ports ?? await freePortBlock([0, 1, 2, 3]);
    const backendPort = options.backendPort ?? base;
    const backendUrl = `http://127.0.0.1:${backendPort}`;
    const backendLog = join(root, "backend.log");
    const backend = kind === "a"
      ? await spawnPinnedNodeBackend({ workspace, port: backendPort, owner, companionToken, logPath: backendLog })
      : spawnRustBackend({
        workspace, companionDir: kind === "c" ? companionDir : null,
        port: backendPort, owner, companionToken, logPath: backendLog,
      });
    children.push(backend);
    const health = kind === "a"
      ? await waitForHealth(backendUrl)
      : await waitForRustReady(backend, backendPort);
    let companion = null;
    if (kind === "c") {
      if (health.pid !== backend.pid) throw new Error("Rust backend health pid does not match the launched process");
    } else {
      const devicePort = options.companionPort ?? backendPort + 2;
      const controlPort = options.controlPort ?? backendPort + 3;
      companion = await spawnNodeCompanion({
        backendPort, devicePort, controlPort, companionToken, controlToken, directory: companionDir,
      });
      children.push(companion.child);
    }
    const tokensFile = join(root, "tokens.json");
    await writeFile(tokensFile, JSON.stringify({ owner, companionToken, controlToken }, null, 2), { mode: 0o600 });
    return {
      kind, root, workspace, companionDir, backendUrl, tokensFile,
      backendPid: backend.pid,
      companionUrl: companion ? `http://127.0.0.1:${options.companionPort ?? backendPort + 2}` : backendUrl,
      controlUrl: companion ? `http://127.0.0.1:${options.controlPort ?? backendPort + 3}` : null,
      control: companion?.control ?? null,
      seededCompanion,
      close,
    };
  } catch (error) {
    await close();
    throw error;
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const { values, positionals } = parseArgs({
    allowPositionals: true,
    options: {
      "show-tokens": { type: "boolean", default: false },
      "backend-port": { type: "string" },
      "companion-port": { type: "string" },
      "control-port": { type: "string" },
      keep: { type: "boolean", default: false },
    },
  });
  const kind = positionals[0];
  const launched = await launchTopology(kind, {
    backendPort: values["backend-port"] ? Number(values["backend-port"]) : undefined,
    companionPort: values["companion-port"] ? Number(values["companion-port"]) : undefined,
    controlPort: values["control-port"] ? Number(values["control-port"]) : undefined,
  }).catch((error) => {
    console.error(`failed to launch topology ${kind ?? "(none)"}: ${error.message}`);
    process.exitCode = 1;
    return null;
  });
  if (!launched) process.exit(1);
  const summary = {
    topology: launched.kind,
    backend: launched.backendUrl,
    companion: launched.companionUrl,
    control: launched.controlUrl,
    workspace: launched.workspace,
    companionDir: launched.companionDir,
    tokensFile: launched.tokensFile,
    backendLog: join(launched.root, "backend.log"),
  };
  console.log(JSON.stringify(summary, null, 2));
  if (values["show-tokens"]) {
    const { readFile } = await import("node:fs/promises");
    console.log(await readFile(launched.tokensFile, "utf8"));
  } else {
    console.log("Owner tokens are in the 0600 tokens file above, never in process arguments or logs.");
  }
  const shutdown = async () => {
    await launched.close({ keep: values.keep });
    process.exit(0);
  };
  process.on("SIGINT", shutdown);
  process.on("SIGTERM", shutdown);
  await once(process, "SIGINT").catch(() => {});
}
