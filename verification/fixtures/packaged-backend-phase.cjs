const { mkdirSync, readFileSync } = require("node:fs");
const net = require("node:net");
const { join } = require("node:path");
const { pathToFileURL } = require("node:url");
const { app, utilityProcess } = require("electron");

const root = process.env.OMB_PHASE_ROOT;
const resources = process.env.OMB_PACKAGED_RESOURCES;
const workspace = join(root, "workspace");
const phase = process.env.OMB_PHASE;
const token = process.env.OMB_PHASE_OWNER;
const ownerHeader = "x-openmausbot-desktop-owner";
const repository = join(__dirname, "..", "..");
const fixtures = join(repository, "server", "testing", "fixtures");

for (const key of ["userData", "sessionData", "logs"]) {
  mkdirSync(join(root, "electron", phase, key), { recursive: true });
  app.setPath(key, join(root, "electron", phase, key));
}
app.disableHardwareAcceleration();
app.dock?.hide();

const load = (file) => import(pathToFileURL(join(repository, "electron", file)).href);
const result = { phase };
const lines = [];
const log = (line) => lines.push(String(line));

function freePort() {
  return new Promise((resolve, reject) => {
    const server = net.createServer();
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const { port } = server.address();
      server.close(() => resolve(port));
    });
  });
}

async function holdPort() {
  const server = net.createServer((socket) => socket.destroy());
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  return server;
}

async function main() {
  const [{ acquireDataDirLease }, { startServerChild, desktopServerBackend }, { postDesktopMutationToken }, { serverChildLaunch }, { pollServerIdentity }] = await Promise.all([
    load("data-dir-lease.mjs"), load("rust-server-child.mjs"), load("desktop-mutation-token.mjs"), load("server-child-launch.mjs"), load("server-boot-probe.mjs"),
  ]);
  const lease = acquireDataDirLease(workspace);
  const children = [];
  const home = join(root, "home");
  const temp = join(home, "tmp");
  mkdirSync(temp, { recursive: true });

  async function start(port, backend) {
    const env = {
      HOME: home, TMPDIR: temp, TMP: temp, TEMP: temp, PATH: "/usr/bin:/bin", LANG: "en_US.UTF-8",
      ...lease.utilityServerLeaseEnvironment(),
      OMB_DATA_DIR: workspace, OMB_DESKTOP_PARENT: "1", OMB_PORT: String(port), OMB_WEBHOOK_PORT: String(port + 1),
      OMB_STATIC_DIR: join(resources, "ui"), OMB_RESOURCES_PATH: resources, OMB_SKILLS_DIR: join(resources, "skills"),
      OMB_APP_VERSION: app.getVersion(), OMB_USER_DATA: app.getPath("userData"), OMB_CREDENTIAL_STORE: "ok",
      OMB_TEST_SEALED_PATH: "1", OMB_DISABLE_ANNOUNCEMENTS: "1", OMB_DISABLE_MODEL_MANIFEST_FETCH: "1", OMB_VERIFY_LOOPBACK_ONLY: "1",
      OMB_USAGE_DATA_OPTED_OUT: "1",
      ...(backend ? { OMB_DESKTOP_BACKEND: backend } : {}),
    };
    const { entry } = serverChildLaunch({ resourcesPath: resources, userData: app.getPath("userData") });
    const proc = startServerChild({
      resourcesPath: resources, env, dataDir: workspace, log, backend: desktopServerBackend(env),
      forkNode: () => utilityProcess.fork(entry, [], { env, stdio: ["ignore", "pipe", "pipe"] }),
    });
    children.push(proc);
    let exited = false;
    const exit = new Promise((resolve) => proc.once("exit", (code) => { exited = true; resolve(code); }));
    proc.stdout?.on("data", (d) => log(`[out] ${String(d).trimEnd()}`));
    proc.stderr?.on("data", (d) => log(`[err] ${String(d).trimEnd()}`));
    proc.once("spawn", () => postDesktopMutationToken(proc, token, null, log));
    const identity = await pollServerIdentity({ port, pid: () => proc.pid, bootTimeoutMs: 20_000, isExited: () => exited });
    if (identity.outcome === "ready") postDesktopMutationToken(proc, token, null, log);
    const kind = typeof proc.stdin?.write === "function" ? "rust" : "node";
    return { proc, port, kind, outcome: identity.outcome, exit, url: `http://127.0.0.1:${port}` };
  }

  async function stop(server) {
    server.proc.kill();
    return server.exit;
  }

  const banner = async (server, method, file) => {
    const headers = { [ownerHeader]: token };
    for (let attempt = 0; ; attempt++) {
      const response = await fetch(`${server.url}/api/workspace/banner`, {
        method, headers, ...(file ? { body: readFileSync(join(fixtures, file)) } : {}), signal: AbortSignal.timeout(5_000),
      });
      const bytes = Buffer.from(await response.arrayBuffer());
      if (response.status !== 401 || attempt >= 20) {
        return { status: response.status, etag: response.headers.get("etag"), type: response.headers.get("content-type"), size: bytes.length, body: response.status >= 300 ? bytes.toString("utf8") : undefined };
      }
      await new Promise((resolve) => setTimeout(resolve, 100));
    }
  };

  try {
    const backend = phase.startsWith("rust") ? "rust" : undefined;
    if (phase === "rust-refused") {
      const refused = await start(await freePort(), backend);
      Object.assign(result, { outcome: refused.outcome, exitCode: await refused.exit });
      return;
    }
    if (backend === "rust") {
      const held = await holdPort();
      const busy = await start(held.address().port, backend);
      result.busyPort = { kind: busy.kind, outcome: busy.outcome };
      if (busy.outcome !== "exited") await stop(busy);
      held.close();
    }
    const server = await start(await freePort(), backend);
    result.kind = server.kind;
    result.outcome = server.outcome;
    if (server.outcome !== "ready") throw new Error(`server ${server.outcome}`);
    result.read = await banner(server, "GET");
    result.write = await banner(server, "PUT", process.env.OMB_PHASE_WRITE);
    result.readBack = await banner(server, "GET");
    if (server.kind === "rust") {
      try {
        server.proc.postMessage({ type: "openmausbot:local-computer" });
        result.bridge = "accepted";
      } catch (error) {
        result.bridge = error.code;
      }
    }
    const rival = await start(await freePort(), server.kind === "rust" ? "node" : "rust");
    result.rival = { kind: rival.kind, outcome: rival.outcome, exit: rival.outcome === "exited" ? await rival.exit : await stop(rival) };
    result.stillServing = (await fetch(`${server.url}/api/health`)).ok;
    result.exitCode = await stop(server);
  } finally {
    for (const child of children) child.kill();
    lease.release();
    result.log = lines.slice(-40);
  }
}

app.whenReady().then(main).then(() => {
  process.stdout.write(`${JSON.stringify(result)}\n`);
  app.exit(0);
}, (error) => {
  result.error = String(error?.stack ?? error);
  process.stdout.write(`${JSON.stringify(result)}\n`);
  app.exit(1);
});
