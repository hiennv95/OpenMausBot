const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");
const { mkdirSync } = require("node:fs");
const { join } = require("node:path");
const { pathToFileURL } = require("node:url");

function runRust(mode, env) {
  const result = spawnSync(env.OMB_TEST_RUST_LEASE_WORKER, ["--ignored", "--exact", "delegated_lease_worker"], {
    env: { ...env, OMB_LEASE_WORKER_MODE: mode }, encoding: "utf8", timeout: 10000,
  });
  assert.ifError(result.error);
  assert.equal(result.status, 0, result.stdout + result.stderr);
}

if (process.parentPort) {
  process.parentPort.once("message", () => process.exit(0));
  runRust("reject", process.env);
  process.parentPort.postMessage({ parent: process.ppid });
} else {
  const { app, utilityProcess } = require("electron");
  const root = process.env.OMB_TEST_ELECTRON_LEASE_ROOT;
  for (const key of ["userData", "sessionData", "logs", "workspace"]) {
    mkdirSync(join(root, key));
    if (key !== "workspace") app.setPath(key, join(root, key));
  }
  app.disableHardwareAcceleration();
  const deadline = setTimeout(() => {
    console.error("Electron did not finish the delegation probe");
    app.exit(1);
  }, 30000);

  app.whenReady().then(async () => {
    const source = process.env.OMB_VERIFY_UPSTREAM_SOURCE;
    const { acquireDataDirLease } = await import(pathToFileURL(join(source, "electron/data-dir-lease.mjs")));
    const workspace = join(root, "workspace");
    const owner = acquireDataDirLease(workspace);
    const env = { ...process.env, ...owner.utilityServerLeaseEnvironment(), OMB_LEASE_CRASH_FIXTURE: workspace };
    const helper = utilityProcess.fork(__filename, [], { env, stdio: ["ignore", "pipe", "pipe"] });
    try {
      const exited = new Promise(resolve => helper.once("exit", resolve));
      const topology = await new Promise((resolve, reject) => {
        helper.once("message", resolve);
        helper.once("exit", () => reject(new Error("utility process did not report its parent")));
      });
      assert.equal(topology.parent, process.pid);
      helper.postMessage("exit");
      assert.equal(await exited, 0);
      runRust("release", env);
      console.log(`Electron ${process.versions.electron}: direct Rust child acquired; relayed credential refused`);
    } finally {
      helper.kill();
      owner.release();
    }
  }).then(() => {
    clearTimeout(deadline);
    app.exit(0);
  }, error => {
    clearTimeout(deadline);
    console.error(error);
    app.exit(1);
  });
}
