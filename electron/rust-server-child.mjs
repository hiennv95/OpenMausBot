import { spawn as spawnProcess } from "node:child_process";
import { randomUUID } from "node:crypto";
import { EventEmitter } from "node:events";
import fs from "node:fs";
import path from "node:path";

const OWNER_MESSAGE = "openmausbot:desktop-mutation-token";
/** Every message omb-backend reads from its stdin. */
const RUST_MESSAGES = new Set([OWNER_MESSAGE, "openmausbot:link-commands"]);

export const RUST_BRIDGE_UNSUPPORTED = "OMB_RUST_BACKEND_UNSUPPORTED";

/** Host-to-server bridges omb-backend has no receiver for, by feature. */
export const RUST_MISSING_BRIDGES = Object.freeze({
  "trusted approval mode": ["approval-trusted-mode-set", "approval-trusted-mode-confirm", "approval-trusted-mode-activate", "approval-trusted-mode-finalize", "approval-trusted-mode-commit"],
  "local computer grant": ["openmausbot:local-computer"],
  "browser pane": ["openmausbot:browser-pane"],
  "cloud login handoff": ["openmausbot:login-handoff"],
  "company models": ["openmausbot:managed-desktop", "openmausbot:managed-desktop-policy", "openmausbot:managed-desktop-identity"],
  "organization library": ["openmausbot:managed-library"],
  "connected apps": ["openmausbot:managed-composio"],
  "included pages": ["openmausbot:included-pages"],
  "included X": ["openmausbot:included-x"],
  "phone link notice": ["openmausbot:phone-link"],
  "phone push": ["openmausbot:phone-push-access"],
  "phone credential entry": ["openmausbot:phone-secret-key", "openmausbot:phone-secret-save-result"],
  "boat sign-in": ["openmausbot:boat-sign-in-store-result"],
  "tailnet sharing": ["openmausbot:tailnet-share"],
  "app listener guard": ["openmausbot:own-listeners"],
  "place chat": ["openmausbot:place-session", "openmausbot:place-bot"],
});

function unsupported(type) {
  const feature = Object.keys(RUST_MISSING_BRIDGES).find((name) => RUST_MISSING_BRIDGES[name].includes(type)) ?? type ?? "unknown message";
  return Object.assign(new Error(`Feature not yet on the Rust backend: ${feature}.`), { code: RUST_BRIDGE_UNSUPPORTED });
}

export function desktopServerBackend(env = process.env) {
  return env.OMB_DESKTOP_BACKEND === "rust" ? "rust" : "node";
}

export function rustServerBinary({ resourcesPath, env = process.env, platform = process.platform, exists = fs.existsSync }) {
  if (env.OMB_RUST_BIN) return env.OMB_RUST_BIN;
  const bundled = path.join(resourcesPath, platform === "win32" ? "omb-backend.exe" : "omb-backend");
  return exists(bundled) ? bundled : null;
}

export const RUST_BACKEND_UNAVAILABLE = "OMB_RUST_BACKEND_UNAVAILABLE";

export function executableTarget(bytes) {
  if (bytes.length >= 8 && bytes.readUInt32LE(0) === 0xfeedfacf) {
    return { 0x0100000c: "darwin-arm64", 0x01000007: "darwin-x64" }[bytes.readUInt32LE(4)] ?? null;
  }
  if (bytes.length >= 20 && bytes.readUInt32BE(0) === 0x7f454c46 && bytes[4] === 2 && bytes[5] === 1) {
    return { 62: "linux-x64", 183: "linux-arm64" }[bytes.readUInt16LE(18)] ?? null;
  }
  if (bytes.length >= 0x40 && bytes[0] === 0x4d && bytes[1] === 0x5a) {
    const pe = bytes.readUInt32LE(0x3c);
    if (pe <= bytes.length - 6 && bytes.readUInt32BE(pe) === 0x50450000) {
      return { 0x8664: "win32-x64", 0xaa64: "win32-arm64" }[bytes.readUInt16LE(pe + 4)] ?? null;
    }
  }
  return null;
}

function binaryProblem(binary, machine) {
  if (!binary) return "omb-backend was not found in the app's resources";
  let bytes;
  try {
    const fd = fs.openSync(binary, "r");
    try {
      bytes = Buffer.alloc(4096);
      bytes = bytes.subarray(0, fs.readSync(fd, bytes, 0, bytes.length, 0));
    } finally {
      fs.closeSync(fd);
    }
  } catch (error) {
    return error?.code === "ENOENT" ? `omb-backend was not found at ${binary}` : `omb-backend at ${binary} cannot be read: ${error?.message ?? error}`;
  }
  const target = executableTarget(bytes);
  if (!target) return `${binary} is not a ${machine} executable`;
  if (target !== machine) return `${binary} is built for ${target}, this machine is ${machine}`;
  return null;
}

function unavailableChild(message) {
  const child = new EventEmitter();
  child.pid = undefined;
  child.rustBackendUnavailable = true;
  child.kill = () => true;
  child.postMessage = () => {
    throw Object.assign(new Error(message), { code: RUST_BACKEND_UNAVAILABLE });
  };
  setImmediate(() => child.emit("exit", 1, null));
  return child;
}

export function startServerChild({ resourcesPath, env, dataDir, log, forkNode, backend = desktopServerBackend(), binaryFor = rustServerBinary, spawnRust = spawnRustServer, platform = process.platform, arch = process.arch }) {
  if (backend !== "rust") return forkNode();
  const binary = binaryFor({ resourcesPath });
  const problem = binaryProblem(binary, `${platform}-${arch}`);
  if (!problem) return spawnRust({ binary, env, dataDir, log });
  const message = `OMB_DESKTOP_BACKEND=rust, but ${problem}. The Node server was not started.`;
  log(message);
  return unavailableChild(message);
}

export function ensureEnvironmentId(dataDir) {
  const file = path.join(dataDir, "environment-id");
  if (fs.existsSync(file)) return;
  fs.mkdirSync(dataDir, { recursive: true, mode: 0o700 });
  try {
    fs.writeFileSync(file, `${randomUUID()}\n`, { flag: "wx", mode: 0o600 });
  } catch (error) {
    if (error?.code !== "EEXIST") throw error;
  }
}

/** Starts omb-backend as the server child. postMessage throws for every bridge it does not read. */
export function spawnRustServer({ binary, env, dataDir, spawn = spawnProcess, log = () => {} }) {
  ensureEnvironmentId(dataDir);
  const child = spawn(binary, [], { env, stdio: ["pipe", "pipe", "pipe"], windowsHide: true });
  child.stdin.on("error", (error) => log(`rust server stdin: ${error?.message ?? error}`));
  // Node 26.13 emits only "error" then "close" when the binary cannot start; no "exit" ever follows.
  child.on("error", (error) => {
    log(`rust server: ${error?.message ?? error}`);
    if (child.pid === undefined) child.emit("exit", 1, null);
  });
  child.postMessage = (message) => {
    if (!RUST_MESSAGES.has(message?.type)) {
      const error = unsupported(message?.type);
      log(`rust server: ${error.message}`);
      throw error;
    }
    child.stdin.write(`${JSON.stringify(message)}\n`);
  };
  return child;
}
