import { spawn as spawnProcess } from "node:child_process";
import { randomUUID } from "node:crypto";
import fs from "node:fs";
import path from "node:path";

const OWNER_MESSAGE = "openmausbot:desktop-mutation-token";

export function desktopServerBackend(env = process.env) {
  return env.OMB_DESKTOP_BACKEND === "node" ? "node" : "rust";
}

export function rustServerBinary({ resourcesPath, env = process.env, exists = fs.existsSync }) {
  if (env.OMB_RUST_BIN) return env.OMB_RUST_BIN;
  const bundled = path.join(resourcesPath, "omb-backend");
  return exists(bundled) ? bundled : null;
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

/** Starts omb-backend as the server child. Host IPC messages other than the owner token have no receiver here and are dropped. */
export function spawnRustServer({ binary, env, dataDir, spawn = spawnProcess, log = () => {} }) {
  ensureEnvironmentId(dataDir);
  const child = spawn(binary, [], { env, stdio: ["pipe", "pipe", "pipe"] });
  child.stdin.on("error", (error) => log(`rust server stdin: ${error?.message ?? error}`));
  child.postMessage = (message) => {
    if (message?.type !== OWNER_MESSAGE) {
      log(`rust server: not forwarding ${message?.type ?? "message"}; this backend has no host IPC`);
      return;
    }
    child.stdin.write(`${JSON.stringify(message)}\n`);
  };
  return child;
}
