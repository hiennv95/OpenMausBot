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

export function launchVerificationServer(env = {}, ...args) {
  return launchFixture({ ...env, OMB_VERIFY_LOOPBACK_ONLY: "1", OMB_VERIFY_UPSTREAM_SOURCE: upstreamPath("."), ...(process.env.OMB_TEST_HOME ? { OMB_TEST_HOME: process.env.OMB_TEST_HOME } : {}) }, ...args);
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
