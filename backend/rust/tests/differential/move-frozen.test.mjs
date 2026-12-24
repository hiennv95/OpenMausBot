import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { callers, fetchBoth, view } from "./cloud-send-callers.mjs";

const owner = "admin phone";
const WRITES = [
  ["POST", "/api/cloud-send/scope", { v: 1, bots: [] }],
  ["POST", "/api/cloud-send/lease", { v: 1, holder: "h", label: "l" }],
  ["POST", "/api/cloud-send/arrived", { v: 1, computer: "c", webhooks: [] }],
  ["POST", "/api/cloud-send/home", { v: 1 }],
  ["PUT", "/api/cloud-send/kind", { v: 1 }],
  ["DELETE", "/api/cloud-send/kind?key=app-event:x", undefined],
  ["POST", "/api/cloud-send/memory", { v: 1 }],
  ["POST", "/api/cloud-send/verify-secrets", { nonce: "x".repeat(43) }],
];

for (const format of [2, 3]) {
  test(`a frozen folder answers the routes of a move as Node does, format ${format}`, { timeout: 600_000 }, async (t) => {
    const found = await callers(t, format, { names: ["one"], files: () => ({ "moved.json": { v: 1, at: 1 } }) });
    for (const [method, path, body] of WRITES) {
      const [theirs, ours] = await fetchBoth(found, owner, method, path, body === undefined ? undefined : JSON.stringify(body));
      assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), `${method} ${path}`);
    }
    for (const side of found.sides) assert.equal(existsSync(join(side.dir, "moved-from.json")), false);
  });
}
