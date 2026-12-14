import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { launchVerificationServer as launchFixture } from "../scripts/control-omb.ts";

export function upstreamPath(path) {
  const source = process.env.OMB_VERIFY_UPSTREAM_SOURCE;
  if (!source) throw new Error("Run this check through node verification/with-upstream.mjs");
  return join(source, path);
}

export function importUpstream(path) {
  return import(pathToFileURL(upstreamPath(path)));
}

export function launchVerificationServer(env = {}, ...args) {
  return launchFixture({ ...env, OMB_VERIFY_LOOPBACK_ONLY: "1", OMB_VERIFY_UPSTREAM_SOURCE: upstreamPath(".") }, ...args);
}
