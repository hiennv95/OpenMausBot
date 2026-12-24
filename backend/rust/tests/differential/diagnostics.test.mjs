// The diagnostics routes on the Rust binary against pinned Node over seeded workspaces of format 2 and 3: the same
// answers, the same launch record on disk, nothing private in any answer, and the record kept across a Rust restart.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { homedir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { jsonHeaders, request, startPlace } from "./handoff-run-rig.mjs";

const start = Date.now() - 20_000;
const hiddenMain = { from: "main", launchId: "diagnose-0001", processStart: start, appVersion: "1.2.3", platform: "darwin", arch: "arm64", hidden: true,
  marks: { codeStart: 2, ready: 90, splashShown: 200, serverForked: 300, serverListening: 800, windowShown: 1_200 }, spans: { keychain: 40, lease: 3 },
  children: [{ name: "ps", ms: 12 }, { name: "secret-tool", ms: 4 }], net: { accounts: { n: 1, ms: 80 } } };

async function play(kind, format) {
  const place = await startPlace(kind, format, { names: ["walk"] });
  try {
    const send = (method, path, body) => request(place.url, path, { method, headers: jsonHeaders(place.desk), ...(body === undefined ? {} : { body: typeof body === "string" ? body : JSON.stringify(body) }) });
    const answers = [];
    for (const [method, path, body] of [
      ["GET", "/api/diagnostics/bots"], ["GET", "/api/diagnostics/storage"], ["GET", "/api/diagnostics/memory-pressure"],
      ["POST", "/api/diagnostics/storage/measure"], ["POST", "/api/diagnostics/launch", "not json"], ["POST", "/api/diagnostics/launch", { from: "page", timeOrigin: 5 }],
      ["POST", "/api/diagnostics/launch", hiddenMain], ["POST", "/api/diagnostics/launch", hiddenMain],
      ["POST", "/api/diagnostics/launch", { from: "page", timeOrigin: start + 1_000, marks: { chatDrawn: 300 } }],
    ]) answers.push({ method, path, ...(await send(method, path, body)) });
    const unsigned = await request(place.url, "/api/diagnostics/bots", { headers: { origin: place.url } });
    const saved = JSON.parse(await readFile(join(place.dir, "launch-timings.json"), "utf8"));
    const performance = await send("GET", "/api/diagnostics/performance");
    let after = null;
    if (kind === "rust") {
      await place.stopRust();
      await place.startRust();
      after = await send("POST", "/api/diagnostics/launch", hiddenMain);
    }
    const text = JSON.stringify(answers);
    for (const secret of [place.dir, homedir(), place.owner]) assert.ok(!text.includes(secret), `an answer holds ${secret === place.owner ? "the owner token" : "a path"}`);
    return { answers, unsigned: unsigned.status, saved, performance: performance.status, after };
  } finally {
    await place.close();
  }
}

for (const format of [2, 3]) {
  test(`diagnostics answer like pinned Node and keep the launch record, on format ${format}`, { timeout: 240_000 }, async () => {
    const [node, rust] = await Promise.all([play("node", format), play("rust", format)]);
    assert.deepEqual(rust.answers, node.answers);
    // Node under the desktop app adds its own part (what it spawned, when it started and booted); Rust keeps none.
    const [nodeLaunch] = node.saved.ring;
    assert.ok(nodeLaunch.parts.includes("server"), JSON.stringify(nodeLaunch.parts));
    const withoutServer = structuredClone(node.saved);
    const [launch] = withoutServer.ring;
    launch.parts = launch.parts.filter((part) => part !== "server");
    launch.children = launch.children.filter((child) => child.where !== "server");
    delete launch.ms.serverStarted;
    delete launch.spans.serverBoot;
    assert.deepEqual(rust.saved, withoutServer);
    assert.equal(node.saved.ring.length, 1);
    assert.ok([401, 403].includes(rust.unsigned), String(rust.unsigned));
    assert.equal(node.performance, 200);
    assert.equal(rust.performance, 404);
    assert.deepEqual(rust.after, { status: 200, body: { ok: true, complete: true } });
  });
}
