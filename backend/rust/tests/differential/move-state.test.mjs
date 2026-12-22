import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdtemp, readFile, symlink, unlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { copyVerificationWorkspace, launchVerificationServer, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
const run = promisify(execFile);

async function request(origin, path, options = {}) {
  const response = await fetch(origin + path, { ...options, signal: AbortSignal.timeout(10_000) });
  const body = await response.text();
  return { status: response.status, body: body ? JSON.parse(body) : null };
}

test("the desktop main process reads Node's saved bot holds and arrivals through Rust", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-move-state-fixture-"));
  let node;
  let rust;
  let lines;
  t.after(async () => {
    await waitForExit(rust, { signal: "SIGTERM" });
    lines?.close();
    await node?.close();
    await removeTempDir(root);
  });
  const env = { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH };
  await run(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, "seed-search", randomUUID()], {
    env, timeout: 30_000,
  });
  const { stdout } = await run(process.execPath, ["--input-type=module", "--eval", `
    import { acquireDataDirLease } from ${JSON.stringify(upstreamPath("server/data-dir-lease.ts"))};
    import { Store } from ${JSON.stringify(upstreamPath("server/store.ts"))};
    import { createBotMoves } from ${JSON.stringify(upstreamPath("server/bot-moves.ts"))};
    import { arrivalsFile } from ${JSON.stringify(upstreamPath("server/move-back.ts"))};
    import { closeThreadRows } from ${JSON.stringify(upstreamPath("server/registry-dual.ts"))};
    import { closeMessageDb } from ${JSON.stringify(upstreamPath("server/message-db.ts"))};
    import { flushLaterSaves } from ${JSON.stringify(upstreamPath("server/save-batch.ts"))};
    const directory = process.env.OMB_DATA_DIR;
    const lease = acquireDataDirLease(directory);
    const now = Date.now();
    const team = { id: "computer-fixture", name: "Fixture laptop" };
    const arrival = arrivalsFile(directory);
    const store = new Store(() => ({ instanceId: "claude", model: "claude-sonnet-5" }));
    const moves = createBotMoves({
      store, now: () => now - 31 * 60_000, selfKind: "server", takesMove: () => true,
      arrivals: arrival, routines: () => null, webhooks: () => null, appEvents: () => null, waits: () => null, busy: () => false,
    });
    const starter = store.bots[0].id;
    const records = {
      live: store.createBot({ name: "Live" }, { seedMessages: false }).id,
      lapsed: store.createBot({ name: "Lapsed" }, { seedMessages: false }).id,
      moved: store.createBot({ name: "Moved" }, { seedMessages: false }).id,
      returning: store.createBot({ name: "Returning" }, { seedMessages: false }).id,
      arrived: store.createBot({ name: "Arrived" }, { seedMessages: false }).id,
    };
    try {
      await moves.hold(records.lapsed, team, { lapse: true });
      for (const key of ["moved", "returning", "arrived"]) {
        await moves.hold(records[key], team);
        moves.moved(records[key], team);
      }
      await moves.hold(records.returning, team, { back: true });
      await moves.hold(records.arrived, team, { back: true });
      const completed = await moves.arrived(records.arrived, team, []);
      if (!completed.arrived) throw new Error(JSON.stringify(completed));
      const returning = store.bot(records.returning).movedTo;
      arrival.put(records.returning, { ...completed.arrived, hold: returning.at });
      console.log(JSON.stringify({ starter, records }));
    } finally {
      flushLaterSaves();
      closeThreadRows();
      closeMessageDb();
      lease.release();
    }
  `], { env, timeout: 30_000 });
  const { starter, records } = JSON.parse(stdout.trim().split("\n").at(-1));
  await writeFile(join(root, "environment-id"), randomUUID());
  const arrivalFile = join(root, "bot-arrivals.json");
  const rosterFile = join(root, "bots.json");
  const arrivals = await readFile(arrivalFile);
  const roster = await readFile(rosterFile);
  const owner = randomBytes(32).toString("base64url");
  node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0" },
    undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (_config, copy) => {
      copyVerificationWorkspace(root, copy);
    }, { starter, members: [starter, ...Object.values(records)] });
  await writeFile(join(node.info.dataDir, "bot-arrivals.json"), arrivals);
  rust = spawn(binary, [], {
    stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1" },
  });
  rust.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  lines = createInterface({ input: rust.stdout });
  const [line] = await once(lines, "line", { signal: AbortSignal.timeout(10_000) });
  assert.match(line, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  const origin = line.split(" ").at(-1);
  const headers = (server) => ({ origin: server, [ownerHeader]: owner });
  await waitFor(async () => (await request(origin, "/api/auth/session", { headers: headers(origin) })).status === 200, 3_000);

  const path = (id) => `/api/bot-moves/${id}`;
  const matches = {
    live: { movedTo: null, holding: false, arrived: null },
    lapsed: { movedTo: { state: "moving" }, holding: false, arrived: null },
    moved: { movedTo: { state: "moved" }, holding: true, arrived: null },
    returning: { movedTo: { state: "moving", back: true }, holding: true, arrived: { place: "server" } },
    arrived: { movedTo: null, holding: false, arrived: { place: "server" } },
  };
  for (const [name, id] of Object.entries(records)) {
    const expected = await request(node.info.url, path(id), { headers: headers(node.info.url) });
    assert.equal(expected.status, 200, JSON.stringify(expected));
    assert.partialDeepStrictEqual(expected.body, matches[name]);
    assert.deepEqual(await request(origin, path(id), { headers: headers(origin) }), expected, name);
  }
  const missing = path("unknown-bot");
  assert.deepEqual(await request(origin, missing, { headers: headers(origin) }),
    await request(node.info.url, missing, { headers: headers(node.info.url) }));
  const moved = path(records.moved);
  const strangers = (server) => [{}, { origin: server }, { ...headers(server), "sec-fetch-site": "same-origin" }, { ...headers(server), origin: "http://example.invalid" }];
  const heard = strangers(origin).map((extra) => request(origin, moved, { headers: extra }));
  const wanted = strangers(node.info.url).map((extra) => request(node.info.url, moved, { headers: extra }));
  assert.deepEqual(await Promise.all(heard), await Promise.all(wanted));
  assert.deepEqual(await request(origin, moved, { headers: headers(origin), method: "PUT" }),
    await request(node.info.url, moved, { headers: headers(node.info.url), method: "PUT" }));
  assert.deepEqual(await readFile(rosterFile), roster);
  assert.deepEqual(await readFile(arrivalFile), arrivals);

  const arrived = path(records.arrived);
  await unlink(arrivalFile);
  assert.equal((await request(origin, arrived, { headers: headers(origin) })).body.arrived, null);
  const nodeArrivals = join(node.info.dataDir, "bot-arrivals.json");
  const sameAnswer = async () => assert.deepEqual(await request(origin, arrived, { headers: headers(origin) }),
    await request(node.info.url, arrived, { headers: headers(node.info.url) }));
  await unlink(nodeArrivals);
  await writeFile(arrivalFile, "{");
  await writeFile(nodeArrivals, "{");
  await sameAnswer();
  await unlink(arrivalFile);
  await unlink(nodeArrivals);
  await symlink(rosterFile, arrivalFile);
  await symlink(join(node.info.dataDir, "bots.json"), nodeArrivals);
  await sameAnswer();
});
