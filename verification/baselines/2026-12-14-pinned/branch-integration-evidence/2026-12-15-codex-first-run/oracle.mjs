import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { connect } from "node:net";
import { once } from "node:events";
const probe = connect({ host: "192.0.2.1", port: 443, signal: AbortSignal.timeout(1000) });
await assert.rejects(once(probe, "connect"), { code: /^(EPERM|EACCES)$/ });
const pinned = join(process.env.OMB_VERIFY_UPSTREAM_SOURCE, "server/drivers/codex-login.ts");
const { readCodexLogin } = await import(pathToFileURL(pinned));
const home = await mkdtemp(join(tmpdir(), "omb-first-run-node-"));
try {
  const status = await readCodexLogin(process.env.OMB_TEST_CODEX_CLI, {
    PATH: process.env.PATH, HOME: home, TMPDIR: home,
  });
  assert.deepEqual(status, { status: "signed-out", apiKey: false });
  console.log(JSON.stringify(status));
} finally {
  await rm(home, { recursive: true, force: true });
}
