import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnRustServer } from "/Volumes/CORSAIR/projects/openmuse/.claude/worktrees/wizardly-payne-c0df4e/electron/rust-server-child.mjs";
import { acquireDataDirLease } from "/Volumes/CORSAIR/projects/openmuse/.claude/worktrees/wizardly-payne-c0df4e/electron/data-dir-lease.mjs";

const repo = "/Volumes/CORSAIR/projects/openmuse/.claude/worktrees/wizardly-payne-c0df4e";
const binary = process.env.OMB_RUST_BIN ?? path.join(repo, "backend/rust/target/release/omb-backend");
const logFile = path.join(repo, "verification/baselines/2026-12-17-p0/desktop/headless-launch.log");
const root = fs.mkdtempSync(path.join(os.tmpdir(), "omb-desktop-headless-"));
const dataDir = path.join(root, "data");
const staticDir = path.join(root, "ui");
fs.mkdirSync(staticDir, { recursive: true });
fs.writeFileSync(path.join(staticDir, "index.html"), "<!doctype html><title>OpenMausBot</title>");
const lines = [];
const log = (m) => { lines.push(`${new Date().toISOString()} ${m}`); };
fs.mkdirSync(dataDir, { recursive: true, mode: 0o700 });
const lease = acquireDataDirLease(dataDir);
const env = {
  ...lease.utilityServerLeaseEnvironment(),
  PATH: process.env.PATH, HOME: root,
  OMB_DESKTOP_PARENT: "1", OMB_DATA_DIR: dataDir, OMB_PORT: "0",
  OMB_STATIC_DIR: staticDir, OMB_RESOURCES_PATH: root, OMB_APP_VERSION: "0.0.0-headless",
};
const child = spawnRustServer({ binary, env, dataDir, log });
let port;
let out = "";
child.stdout.on("data", (d) => { out += d; log(`[out] ${String(d).trimEnd()}`); const m = /openmausbot server on http:\/\/127\.0\.0\.1:(\d+)/.exec(out); if (m && !port) port = Number(m[1]); });
child.stderr.on("data", (d) => log(`[err] ${String(d).trimEnd()}`));
child.on("exit", (code, signal) => log(`exit code=${code} signal=${signal}`));
child.postMessage({ type: "openmausbot:desktop-mutation-token", token: "headlesstoken0123456789", companionToken: null });
try { child.postMessage({ type: "openmausbot:phone-secret-key", key: "not-forwarded" }); } catch (error) { log(`bridge error code=${error.code} message=${error.message}`); }
const deadline = Date.now() + 20000;
while (!port && Date.now() < deadline) await new Promise((r) => setTimeout(r, 100));
let result = { ok: false };
if (port) {
  const res = await fetch(`http://127.0.0.1:${port}/api/health`);
  const body = await res.json();
  log(`health status=${res.status} body=${JSON.stringify(body)}`);
  result = { ok: res.ok && body.app === "openmausbot" && body.pid === child.pid && body.static === true, port, pid: child.pid, body };
  const rootRes = await fetch(`http://127.0.0.1:${port}/`);
  log(`GET / status=${rootRes.status} type=${rootRes.headers.get("content-type")}`);
  result.root = rootRes.status;
  const missing = await fetch(`http://127.0.0.1:${port}/api/browser/status`);
  result.missingRoute = { status: missing.status, body: (await missing.text()).slice(0, 200) };
  log(`GET /api/browser/status status=${missing.status} body=${result.missingRoute.body}`);
} else log("no listening line within 20s");
child.kill();
await new Promise((r) => setTimeout(r, 1500));
log(`host lease released=${lease.release()}`);
log(`identity probe ${result.ok ? "PASS" : "FAIL"}`);
fs.writeFileSync(logFile, lines.join("\n") + "\n");
fs.writeFileSync(logFile.replace(/\.log$/, ".json"), JSON.stringify({ ...result, dataDirWrittenFiles: fs.readdirSync(dataDir) }, null, 2) + "\n");
console.log(JSON.stringify(result));
