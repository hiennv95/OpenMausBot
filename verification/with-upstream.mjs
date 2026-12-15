import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import { constants, copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pipeline } from "node:stream/promises";
import { fileURLToPath } from "node:url";

const [command, ...args] = process.argv.slice(2);
if (!command) throw new Error("Usage: node verification/with-upstream.mjs <command> [arguments...]");

const repository = fileURLToPath(new URL("..", import.meta.url));
const revision = readFileSync(new URL("upstream.lock", import.meta.url), "utf8").trim();
if (!/^[a-f0-9]{40}$/.test(revision)) throw new Error("Expected a full Git commit in verification/upstream.lock");

async function requireSuccess(child) {
  const [exitCode, signal] = await once(child, "close");
  if (exitCode !== 0) throw new Error(`${child.spawnfile} failed (${exitCode ?? signal})`);
}

async function extractReference(source) {
  const archive = spawn("git", ["archive", revision, "--", ".", ":(exclude)enterprise"], {
    cwd: repository, stdio: ["ignore", "pipe", "inherit"],
  });
  const extract = spawn("tar", ["-xf", "-", "-C", source], {
    stdio: ["pipe", "ignore", "inherit"],
  });
  const results = await Promise.allSettled([
    requireSuccess(archive),
    requireSuccess(extract),
    pipeline(archive.stdout, extract.stdin),
  ]);
  const failures = results.filter((result) => result.status === "rejected").map((result) => result.reason);
  if (failures.length > 0) throw new AggregateError(failures, "Could not extract pinned upstream archive");
}

const directory = mkdtempSync(join(tmpdir(), "omb-pinned-upstream-"));
try {
  const source = join(directory, "source");
  mkdirSync(source);
  await extractReference(source);
  console.error(`Preparing upstream OSS ${revision} with Node ${process.version}`);
  execFileSync("pnpm", ["--filter", ".", "install", "--frozen-lockfile", "--prod", "--ignore-scripts"], {
    cwd: source, stdio: ["ignore", 2, 2],
  });

  const fixtureDirectory = "backend/rust/tests/fixtures";
  mkdirSync(join(source, fixtureDirectory), { recursive: true });
  for (const file of [
    "companion-devices.mjs", "companion-direct.mjs", "companion-noise.mjs", "harness-mcp-oracle.mjs", "registry-oracle.mjs",
    "task-rollback.mjs",
  ]) {
    copyFileSync(join(repository, fixtureDirectory, file), join(source, fixtureDirectory, file), constants.COPYFILE_EXCL);
  }

  const child = spawn(command === "node" ? process.execPath : command, args, {
    stdio: "inherit",
    env: { ...process.env, OMB_VERIFY_UPSTREAM_SOURCE: source },
  });
  const stop = (signal) => child.kill(signal);
  try {
    process.on("SIGINT", stop);
    process.on("SIGTERM", stop);
    const [status, signal] = await once(child, "exit");
    process.exitCode = status ?? (signal === "SIGINT" ? 130 : 143);
  } finally {
    process.off("SIGINT", stop);
    process.off("SIGTERM", stop);
  }
} finally {
  rmSync(directory, { recursive: true, force: true });
}
