import assert from "node:assert/strict";
import { test } from "node:test";
import { launchVerificationServer, upstreamPath } from "./upstream-source.mjs";

test("the pinned Node server boots as OSS without enterprise source", { timeout: 60_000 }, async () => {
  const server = await launchVerificationServer({}, undefined, undefined, undefined, {
    dir: upstreamPath("enterprise"), licenseKey: "omb1.not.real",
  });
  try {
    const response = await fetch(server.info.url + "/api/edition", { signal: AbortSignal.timeout(5_000) });
    assert.equal(response.status, 200);
    const edition = await response.json();
    assert.equal(edition.edition, "oss");
    assert.deepEqual(edition.features, []);
    assert.match(edition.notice, /no enterprise layer exists/);
  } finally {
    await server.close();
  }
});
