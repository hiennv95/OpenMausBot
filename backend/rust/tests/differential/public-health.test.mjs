import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { launchVerificationServer } from "../../../../verification/upstream-source.mjs";
import { waitForExit } from "../../../../server/testing/cleanup.ts";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));

async function probe(base, path, headers) {
  const response = await fetch(base + path, { headers, signal: AbortSignal.timeout(3_000) });
  return {
    status: response.status,
    type: response.headers.get("content-type"),
    body: await response.json(),
  };
}

test("Rust preserves upstream's public health response", { timeout: 60_000 }, async (t) => {
  const upstream = await launchVerificationServer();
  t.after(() => upstream.close());

  const cases = [
    ["/api/health", { origin: "https://fixture.invalid" }],
    ["/api/health?check=1", { origin: "https://fixture.invalid" }],
    ["/api/health", { "x-forwarded-host": "fixture.invalid" }],
  ];
  const expected = await Promise.all(cases.map(([path, headers]) => probe(upstream.info.url, path, headers)));
  for (const result of expected) {
    assert.deepEqual(result, { status: 200, type: "application/json", body: { app: "openmausbot" } });
  }

  const child = spawn(binary, [], {
    stdio: ["ignore", "pipe", "inherit"],
    env: { OMB_CONTRACT_SNAPSHOT: "/nonexistent/snapshot.json", OMB_CONTRACT_TASK_WRITES: "1" },
  });
  t.after(() => waitForExit(child, { signal: "SIGTERM" }));
  const stdout = createInterface({ input: child.stdout });
  t.after(() => stdout.close());
  const addr = await Promise.race([
    once(stdout, "line", { signal: AbortSignal.timeout(10_000) }).then(([line]) => line),
    once(child, "exit").then(([code, signal]) => assert.fail(`Rust backend exited: ${code ?? signal}`)),
  ]);
  assert.match(addr, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  const base = addr.split(" ").at(-1);

  for (const [index, [path, headers]] of cases.entries()) {
    assert.deepEqual(await probe(base, path, headers), expected[index]);
  }
  const unpublished = [
    ["/api/health", "HEAD", 405],
    ["/api/health", "POST", 405],
    ["/api/bots", "GET", 404],
    ["/api/bots/fixture", "GET", 404],
    ["/api/bots/fixture/tasks", "POST", 404],
    ["/api/bots/fixture/active-branch", "POST", 404],
    ["/api/bots/fixture/messages/message/edit", "POST", 404],
    ["/api/events", "GET", 404],
    ["/api/pair", "POST", 404],
    ["/__contract/companion/pairing", "POST", 404],
  ];
  for (const [path, method, status] of unpublished) {
    const response = await fetch(base + path, { method, signal: AbortSignal.timeout(3_000) });
    await response.arrayBuffer();
    assert.equal(response.status, status, `${method} ${path}`);
  }
});
