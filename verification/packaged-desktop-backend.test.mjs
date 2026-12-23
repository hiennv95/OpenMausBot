import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const repository = fileURLToPath(new URL("..", import.meta.url));
const packaged = process.env.OMB_PACKAGED_RESOURCES;
const electron = createRequire(import.meta.url)("electron");
const phaseScript = join(repository, "verification/fixtures/packaged-backend-phase.cjs");

function runPhase(root, phase, owner, write, extra = {}) {
  const output = execFileSync(electron, [phaseScript], {
    env: { ...process.env, ...extra, OMB_PHASE_ROOT: root, OMB_PACKAGED_RESOURCES: resolve(packaged), OMB_PHASE: phase, OMB_PHASE_OWNER: owner, OMB_PHASE_WRITE: write },
    encoding: "utf8", timeout: 120_000, stdio: ["ignore", "pipe", "ignore"],
  });
  const result = JSON.parse(output.trim().split("\n").at(-1));
  assert.equal(result.error, undefined, `${phase}: ${result.error}\n${result.log?.join("\n")}`);
  return result;
}

const format = (workspace) => JSON.parse(readFileSync(join(workspace, "data-format.json"), "utf8"));
const leases = (workspace) => ["openmausbot-server.lease", ".openmausbot-server-child/openmausbot-server.lease"].filter((name) => existsSync(join(workspace, name)));

for (const layout of [2, 3]) {
  test(`the packaged app keeps Node by default, runs omb-backend on request and hands format ${layout} back to packaged Node`, {
    skip: !packaged && "set OMB_PACKAGED_RESOURCES to a packaged app's resources folder", timeout: 600_000,
  }, () => {
    const root = mkdtempSync(join(tmpdir(), "omb-packaged-backend-"));
    const workspace = join(root, "workspace");
    mkdirSync(workspace);
    const owner = randomBytes(32).toString("base64url");
    try {
      const seed = runPhase(root, "seed", owner, "banner-metadata.png");
      assert.equal(seed.kind, "node", "the default desktop backend is Node");
      assert.equal(seed.write.status, 200, seed.write.body);
      assert.deepEqual({ kind: seed.rival.kind, outcome: seed.rival.outcome }, { kind: "rust", outcome: "exited" });
      assert.notEqual(seed.rival.exit, 0);
      assert.ok(seed.log.some((line) => line.includes("workspace lease owner is still active")));
      assert.ok(seed.log.some((line) => line.includes("open-source edition")));
      assert.equal(seed.stillServing, true);
      assert.equal(seed.exitCode, 0);
      assert.deepEqual(leases(workspace), []);

      if (layout === 3) {
        execFileSync(process.execPath, [join(repository, "backend/rust/tests/fixtures/flip-folder.mjs"), workspace], {
          cwd: repository, env: { ...process.env, OMB_DATA_DIR: workspace }, stdio: ["ignore", "ignore", "inherit"],
        });
      }
      const marker = format(workspace);
      assert.equal(marker.writes ?? marker.format, layout);

      const rust = runPhase(root, "rust", owner, "banner-metadata.webp");
      assert.deepEqual(rust.busyPort, { kind: "rust", outcome: "exited" }, "a taken port ends the attempt so the desktop tries the next one");
      assert.equal(rust.kind, "rust");
      assert.equal(rust.read.status, 200);
      assert.equal(rust.read.etag, seed.readBack.etag, "Rust reads the banner Node wrote");
      assert.equal(rust.write.status, 200, rust.write.body);
      assert.equal(rust.readBack.type, "image/webp");
      assert.equal(rust.bridge, "OMB_RUST_BACKEND_UNSUPPORTED");
      assert.deepEqual({ kind: rust.rival.kind, outcome: rust.rival.outcome }, { kind: "node", outcome: "exited" });
      assert.notEqual(rust.rival.exit, 0);
      assert.equal(rust.stillServing, true);
      assert.equal(rust.exitCode, 0);
      assert.deepEqual(leases(workspace), []);
      assert.deepEqual(format(workspace), marker);

      const back = runPhase(root, "back", owner, "banner-metadata.png");
      assert.equal(back.kind, "node");
      assert.equal(back.read.etag, rust.readBack.etag, "packaged Node reads the banner Rust wrote");
      assert.equal(back.read.type, "image/webp");
      assert.equal(back.write.status, 200, back.write.body);
      assert.equal(back.exitCode, 0);
      assert.deepEqual(format(workspace), marker);

      const again = runPhase(root, "rust-again", owner, "banner-metadata.webp");
      assert.equal(again.kind, "rust");
      assert.equal(again.read.etag, back.readBack.etag, "Rust reopens what Node wrote after the switch back");
      assert.equal(again.write.status, 200, again.write.body);
      assert.equal(again.exitCode, 0);
      assert.deepEqual(leases(workspace), []);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
}

test("with OMB_DESKTOP_BACKEND=rust a missing or foreign-architecture binary stops the start with an explicit error and no Node server", {
  skip: (!packaged && "set OMB_PACKAGED_RESOURCES to a packaged app's resources folder") || (`${process.platform}-${process.arch}` !== "darwin-arm64" && "the foreign binary is an x64 Mach-O"), timeout: 120_000,
}, () => {
  const root = mkdtempSync(join(tmpdir(), "omb-packaged-refused-"));
  mkdirSync(join(root, "workspace"));
  const foreign = join(root, "omb-backend-x64");
  const x64 = Buffer.alloc(32);
  x64.writeUInt32LE(0xfeedfacf, 0);
  x64.writeUInt32LE(0x01000007, 4);
  writeFileSync(foreign, x64, { mode: 0o755 });
  try {
    for (const [binary, reason] of [[join(root, "missing"), /omb-backend was not found/], [foreign, /is built for darwin-x64/]]) {
      const refused = runPhase(root, "rust-refused", randomBytes(32).toString("base64url"), "banner-metadata.png", { OMB_RUST_BIN: binary });
      assert.equal(refused.outcome, "exited");
      assert.equal(refused.exitCode, 1);
      assert.ok(refused.log.some((line) => reason.test(line) && line.includes("The Node server was not started")), refused.log.join("\n"));
      assert.ok(!refused.log.some((line) => line.includes("openmausbot server on")), "a server started anyway");
      assert.deepEqual(leases(join(root, "workspace")), []);
    }
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
