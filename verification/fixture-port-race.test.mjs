import assert from "node:assert/strict";
import { createServer } from "node:http";
import { test } from "node:test";
import { launchVerificationServer as pinnedLauncher } from "../scripts/control-omb.ts";
import { launchVerificationServer, upstreamPath } from "./upstream-source.mjs";

const startupFailure = /did not seed exactly one starter bot/;
const SPAN = 5;

/** Programs that take every port the fixture may pick after its probe released it, answer as a server of this app, and
 * leave once the fixture has read their bots. */
function takePortsOnce(first) {
  const taken = { requests: 0, servers: [] };
  const leave = () => {
    for (const server of taken.servers) {
      server.close();
      server.closeAllConnections();
    }
  };
  return {
    taken,
    configure() {
      if (taken.servers.length) return;
      for (let port = first; port <= first + SPAN + 1; port++) {
        taken.servers.push(createServer((request, response) => {
          taken.requests += 1;
          response.setHeader("content-type", "application/json");
          response.end(request.url === "/api/health" ? '{"app":"openmausbot"}' : '{"bots":[]}', () => {
            if (request.url !== "/api/health") leave();
          });
        }).listen(port, "127.0.0.1"));
      }
    },
    release: leave,
  };
}

const freeRun = () => new Promise((resolve, reject) => {
  const probe = createServer().listen(0, "127.0.0.1", () => {
    const { port } = probe.address();
    probe.close(() => resolve(Math.min(port, 60_000)));
  });
  probe.once("error", reject);
});

const only = (port) => ({ OMB_TEST_PORTS: `${port}-${port + SPAN}` });

test("pinned fixture start reads another program's server when that program takes its probed port", { timeout: 60_000 }, async (t) => {
  const port = await freeRun();
  const decoys = takePortsOnce(port);
  t.after(decoys.release);
  await assert.rejects(
    pinnedLauncher({ ...only(port), OMB_VERIFY_LOOPBACK_ONLY: "1", OMB_VERIFY_UPSTREAM_SOURCE: upstreamPath(".") }, undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, () => decoys.configure()),
    startupFailure,
  );
  assert.ok(decoys.taken.requests >= 2, "the fixture's readiness check reached the other program");
});

test("the verification launcher starts again when its fixture lost the port to another program", { timeout: 60_000 }, async (t) => {
  const port = await freeRun();
  const decoys = takePortsOnce(port);
  t.after(decoys.release);
  const server = await launchVerificationServer(only(port), undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, () => decoys.configure());
  t.after(() => server.close());
  assert.ok(decoys.taken.requests >= 2);
  assert.equal((await fetch(`${server.info.url}/api/health`)).status, 200);
});
