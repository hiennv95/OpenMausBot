import { app, BrowserWindow, session } from "electron";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { isAbsolute, join } from "node:path";
import { createInterface } from "node:readline";
import { finished } from "node:stream/promises";
import { setTimeout as sleep } from "node:timers/promises";
import { pathToFileURL } from "node:url";

const binary = process.argv[2];
const upstream = process.env.OMB_VERIFY_UPSTREAM_SOURCE;
assert.ok(upstream && binary && isAbsolute(binary),
  "Run through verification/with-upstream.mjs and pass the absolute Rust release binary path");
const directory = mkdtempSync(join(tmpdir(), "omb-electron-session-"));
for (const name of ["profile", "session", "logs", "temp", "workspace", "static"]) {
  mkdirSync(join(directory, name));
}
app.setPath("userData", join(directory, "profile"));
app.setPath("sessionData", join(directory, "session"));
app.setPath("temp", join(directory, "temp"));
app.setAppLogsPath(join(directory, "logs"));
app.disableHardwareAcceleration();
app.on("window-all-closed", () => {});
for (const flag of ["disable-background-networking", "disable-component-update", "no-proxy-server"]) {
  app.commandLine.appendSwitch(flag);
}

const workspace = join(directory, "workspace");
const staticDir = join(directory, "static");
const identity = randomUUID();
writeFileSync(join(workspace, "environment-id"), `${identity}\n`);
writeFileSync(join(staticDir, "index.html"), "<!doctype html><title>Desktop session fixture</title>");
const owner = randomBytes(32).toString("base64url");
const wrongOwner = randomBytes(32).toString("base64url");
const helper = (name) => import(pathToFileURL(join(upstream, "electron", `${name}.mjs`)).href);

let child, closed, window, finishing;
async function finish(code) {
  if (finishing) return;
  finishing = true;
  clearTimeout(deadline);
  if (child?.pid) {
    child.kill("SIGTERM");
    const force = setTimeout(() => child.kill("SIGKILL"), 2000);
    await closed;
    clearTimeout(force);
  }
  window?.destroy();
  rmSync(directory, { recursive: true });
  app.exit(code);
}
const deadline = setTimeout(() => {
  console.error("Electron desktop session fixture timed out");
  void finish(1);
}, 20000);
process.once("SIGINT", () => void finish(130));
process.once("SIGTERM", () => void finish(143));

async function verify() {
  await app.whenReady();
  await app.dock?.hide();
  const [{ listeningSignal, pollServerIdentity }, { installServerSessions }, { postDesktopMutationToken }] =
    await Promise.all([helper("server-boot-probe"), helper("server-session"), helper("desktop-mutation-token")]);
  child = spawn(binary, [], {
    cwd: workspace,
    env: { OMB_DESKTOP_PARENT: "1", OMB_PORT: "0", OMB_DATA_DIR: workspace, OMB_STATIC_DIR: staticDir },
    stdio: ["pipe", "pipe", "ignore"],
  });
  closed = new Promise((resolve) => child.once("close", resolve));
  const listening = listeningSignal();
  let exited = false;
  child.once("exit", () => { exited = true; });
  const port = await new Promise((resolve, reject) => {
    child.once("error", reject);
    child.once("exit", (code) => reject(new Error(`Rust exited before announcing loopback readiness (${code})`)));
    createInterface({ input: child.stdout }).on("line", (line) => {
      listening.hear(line);
      const match = /^openmausbot server on http:\/\/127\.0\.0\.1:(\d+)$/.exec(line);
      if (match) resolve(Number(match[1]));
    });
  });
  const health = await pollServerIdentity({
    port, pid: () => child.pid, bootTimeoutMs: 4000, isExited: () => exited,
    isListening: listening.heard, listened: listening.announced,
  });
  assert.equal(health.outcome, "ready");
  let headerToken = null;
  installServerSessions({
    app, defaultSession: session.defaultSession, serverPort: () => port, ownerToken: () => headerToken,
  });
  const origin = `http://127.0.0.1:${port}`;
  window = new BrowserWindow({
    show: false, webPreferences: { sandbox: true, contextIsolation: true, nodeIntegration: false },
  });
  await window.loadURL(origin);
  const getSession = () => window.webContents.executeJavaScript(
    "fetch('/api/auth/session', { cache: 'no-store' }).then(async response => [response.status, await response.json()])",
  );
  function assertDenied([status, body]) {
    assert.equal(status, 401);
    assert.equal(body.errorKey, "serverError.auth.browserNotSignedIn");
  }

  assertDenied(await getSession());
  headerToken = owner;
  assertDenied(await getSession());
  const sent = finished(child.stdin);
  postDesktopMutationToken({
    postMessage(message) { child.stdin.end(`${JSON.stringify(message)}\n`); },
  }, owner, undefined, () => child.stdin.destroy(new Error("private capability transfer failed")));
  await sent;
  const readyBy = Date.now() + 4000;
  let status, body;
  do {
    [status, body] = await getSession();
    if (status === 200) break;
    assertDenied([status, body]);
    await sleep(10);
  } while (Date.now() < readyBy);
  assert.equal(status, 200);
  assert.deepEqual(body, { kind: "loopback", scopes: ["admin", "client"], environmentId: identity });
  headerToken = wrongOwner;
  assertDenied(await getSession());
  headerToken = null;
  assertDenied(await getSession());
  const viewer = session.fromPartition("omb-desktop-session-test-viewer");
  await assert.rejects(viewer.fetch(`${origin}/api/auth/session`), /ERR_BLOCKED_BY_CLIENT/);
  console.log(`Electron ${process.versions.electron}: Rust PID ready, session authorized over private stdin, unauthorized requests refused`);
}

verify().then(() => finish(0), (error) => {
  console.error(error.message.replaceAll(owner, "[redacted]").replaceAll(wrongOwner, "[redacted]"));
  return finish(1);
});
