import { copyFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { launchVerificationServer as launchFixture } from "../scripts/control-omb.ts";

// Node runs test files side by side; server/testing/worker-port.ts keeps the ports of vitest's workers apart by this number.
process.env.VITEST_POOL_ID ??= process.env.NODE_TEST_WORKER_ID ?? "";

export function upstreamPath(path) {
  const source = process.env.OMB_VERIFY_UPSTREAM_SOURCE;
  if (!source) throw new Error("Run this check through node verification/with-upstream.mjs");
  return join(source, path);
}

export function importUpstream(path) {
  return import(pathToFileURL(upstreamPath(path)));
}

const LOST_START = /did not seed exactly one starter bot|did not become ready|exited before it was ready/;

// The pinned fixture frees the port it probed before its server binds it (scripts/control-omb.ts, server/testing/ports.ts),
// so another program on this computer can take it, and the readiness check then reads that program's /api/health.
export async function launchVerificationServer(env = {}, ...args) {
  for (let attempt = 1; ; attempt++) {
    try {
      return await launchFixture({ ...env, OMB_VERIFY_LOOPBACK_ONLY: "1", OMB_VERIFY_UPSTREAM_SOURCE: upstreamPath("."), ...(process.env.OMB_TEST_HOME ? { OMB_TEST_HOME: process.env.OMB_TEST_HOME } : {}) }, ...args);
    } catch (error) {
      if (attempt === 3 || !LOST_START.test(error.message)) throw error;
    }
  }
}

export function copyVerificationWorkspace(source, target) {
  for (const name of ["bots.json", "groups.json", "registry.db", "data-format.json", "messages.db"]) {
    copyFileSync(join(source, name), join(target, name));
  }
  for (const name of ["registry.generation", "registry.db-wal", "messages.db-wal", "brief.json", "person-languages.json"]) {
    try {
      copyFileSync(join(source, name), join(target, name));
    } catch (error) {
      if (error.code !== "ENOENT") throw error;
    }
  }
}
