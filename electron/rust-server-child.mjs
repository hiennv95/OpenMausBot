import { spawn as spawnProcess } from "node:child_process";
import { randomUUID } from "node:crypto";
import fs from "node:fs";
import path from "node:path";

const OWNER_MESSAGE = "openmausbot:desktop-mutation-token";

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
  "terminal link commands": ["openmausbot:link-commands"],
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

export function startServerChild({ resourcesPath, env, dataDir, log, forkNode, backend = desktopServerBackend(), binaryFor = rustServerBinary, spawnRust = spawnRustServer }) {
  const binary = backend === "rust" ? binaryFor({ resourcesPath }) : null;
  if (backend === "rust" && !binary) log("omb-backend not found; starting the Node server");
  return binary ? spawnRust({ binary, env, dataDir, log }) : forkNode();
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

/** Starts omb-backend as the server child. It takes only the owner token; postMessage throws for every other bridge. */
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
    if (message?.type !== OWNER_MESSAGE) {
      const error = unsupported(message?.type);
      log(`rust server: ${error.message}`);
      throw error;
    }
    child.stdin.write(`${JSON.stringify(message)}\n`);
  };
  return child;
}
