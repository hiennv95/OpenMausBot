// Starts the default Rust release the way the desktop host does (owner token on stdin), with the Companion
// directory, and opens one pairing invite. Usage: node gate3-server.mjs <run-dir> <binary> <port>
import { randomBytes } from "node:crypto";
import { writeFileSync } from "node:fs";
import path from "node:path";
import { spawnRustServer } from "../../../../electron/rust-server-child.mjs";
const [run, binary, port] = process.argv.slice(2);
const owner = randomBytes(32).toString("base64url");
const dataDir = path.join(run, "data");
const env = {
  PATH: process.env.PATH, HOME: path.join(run, "home"), OMB_DATA_DIR: dataDir, OMB_PORT: port,
  OMB_DESKTOP_PARENT: "1", OMB_CLAUDE_DISPATCH: "1", OMB_COMPANION_DIR: path.join(run, "companion"),
  OMB_COMPANION_NAME: "Rust gate3 fixture",
};
const log = line => console.log(`[${new Date().toISOString()}] ${line}`);
const child = spawnRustServer({ binary, env, dataDir, log });
child.postMessage({ type: "openmausbot:desktop-mutation-token", token: owner, companionToken: null });
for (let i = 0; i < 100; i++) {
  try { if ((await fetch(`http://127.0.0.1:${port}/api/health`)).ok) break; } catch {}
  await new Promise(r => setTimeout(r, 200));
}
const res = await fetch(`http://127.0.0.1:${port}/api/companion/pairing`, { method: "POST", headers: { "x-openmausbot-desktop-owner": owner } });
const text = await res.text();
log(`pairing invite status=${res.status}`);
writeFileSync(path.join(run, "invite.json"), text, { mode: 0o600 });
writeFileSync(path.join(run, "owner"), owner, { mode: 0o600 });
await new Promise(() => {});
