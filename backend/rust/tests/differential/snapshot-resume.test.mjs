import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { copyFile, mkdtemp, readFile, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { delimiter, dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { copyVerificationWorkspace, launchVerificationServer, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { openSse } from "../../../../server/testing/sse.ts";

const binary = process.env.OMB_RUST_CONTRACT_BIN ?? fileURLToPath(new URL("../../target/contract-fixture/release/omb-backend", import.meta.url));
const snapshotPath = "/api/bots?messages=200&tail=20";

function eventUrl(url, since) {
  return `${url}/api/events?frames=thread&since=${encodeURIComponent(since)}`;
}

async function request(base, path, init) {
  const response = await fetch(base + path, { signal: AbortSignal.timeout(5_000), ...init });
  return { status: response.status, body: await response.json() };
}

function assertSnapshot(result) {
  assert.equal(result.status, 200);
  assert.match(result.body.cursor, /^[\w-]+:\d+$/);
  return result.body;
}

function withoutCursor({ cursor, ...data }) {
  assert.ok(cursor);
  return data;
}

function changeFor(frame, id, title) {
  return frame.kind === "bot" && frame.bot.id === id && frame.bot.tasks?.some((task) => task.title === title);
}

async function readWireEvent(base, cursor, predicate, timeout = 5_000) {
  const response = await fetch(eventUrl(base, cursor), { signal: AbortSignal.timeout(timeout) });
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("content-type"), "text/event-stream");
  assert.equal(response.headers.get("cache-control"), "no-cache");
  assert.equal(response.headers.get("x-accel-buffering"), "no");
  const reader = response.body.pipeThrough(new TextDecoderStream()).getReader();
  let buffer = "";
  try {
    for (;;) {
      const { done, value } = await reader.read();
      assert.equal(done, false, "stream closed before replay");
      buffer += value;
      let boundary;
      while ((boundary = buffer.indexOf("\n\n")) !== -1) {
        const lines = buffer.slice(0, boundary).split("\n");
        buffer = buffer.slice(boundary + 2);
        const data = lines.find((line) => line.startsWith("data: "));
        if (!data) continue;
        const frame = JSON.parse(data.slice(6));
        const id = lines.find((line) => line.startsWith("id: "));
        if (frame.kind === "hello") assert.equal(id, undefined);
        if (predicate(frame)) return { frame, id };
      }
    }
  } finally {
    await reader.cancel();
  }
}

async function checkWireReplay(base, cursor, botId, title) {
  const { frame, id } = await readWireEvent(base, cursor, (frame) => changeFor(frame, botId, title));
  assert.equal(id, `id: ${cursor.split(":")[0]}:${frame.seq}`);
}

async function checkResume(base, cursor) {
  const [epoch, raw] = cursor.split(":");
  for (const [query, header, resumed] of [
    [cursor, undefined, true],
    [cursor, "unparseable", true],
    [cursor, `foreign:${raw}`, true],
    [cursor, `${epoch}:0x+fffff`, true],
    [cursor, `${epoch}:${Number(raw) + 10_000}`, false],
    [`foreign:${raw}`, undefined, false],
  ]) {
    const stream = await openSse(eventUrl(base, query), header ? { "last-event-id": header } : {});
    try {
      const hello = await stream.until((frame) => frame.kind === "hello");
      assert.equal(hello.resumed, resumed, `query=${query} header=${header}`);
      assert.match(hello.cursor, /^[\w-]+:\d+$/);
    } finally {
      stream.close();
    }
  }
}

test("snapshot and SSE preserve the upstream reconnect scenario in isolated workspaces", { timeout: 60_000 }, async (t) => {
  const upstream = await launchVerificationServer({});
  t.after(() => upstream.close());
  const node = upstream.info.url;
  const initial = assertSnapshot(await request(node, snapshotPath));
  const botId = initial.bots[0].id;
  assert.ok(botId);
  const createNodeTask = async (title) => {
    const result = await request(node, `/api/bots/${botId}/tasks`, {
      method: "POST",
      headers: { "content-type": "application/json", origin: node },
      body: JSON.stringify({ title }),
    });
    assert.ok(result.status >= 200 && result.status < 300);
  };
  const replayTitle = "After the snapshot";
  const liveTitle = "After reconnect";
  await createNodeTask(replayTitle);
  const changed = assertSnapshot(await request(node, snapshotPath));
  const oracle = await openSse(eventUrl(node, initial.cursor));
  t.after(() => oracle.close());
  assert.equal((await oracle.until((frame) => frame.kind === "hello")).resumed, true);
  const replayed = await oracle.until((frame) => changeFor(frame, botId, replayTitle));

  const root = await mkdtemp(join(tmpdir(), "omb-rust-snapshot-"));
  t.after(() => removeTempDir(root));
  const fixture = join(root, "snapshot.json");
  await writeFile(join(root, "environment-id"), await readFile(join(upstream.info.dataDir, "environment-id")));
  await writeFile(fixture, JSON.stringify({ epoch: randomBytes(4).toString("hex"), snapshot: withoutCursor(initial) }));
  const child = spawn(binary, [], {
    env: { OMB_DESKTOP_PARENT: "1", OMB_DATA_DIR: root, OMB_CONTRACT_SNAPSHOT: fixture, OMB_SSE_HEARTBEAT_MS: "50" },
    stdio: ["pipe", "pipe", "inherit"],
  });
  t.after(() => waitForExit(child, { signal: "SIGTERM" }));
  const lines = createInterface({ input: child.stdout });
  t.after(() => lines.close());
  const [announced] = await once(lines, "line", { signal: AbortSignal.timeout(10_000) });
  assert.match(announced, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  const rust = announced.split(" ").at(-1);

  const rustInitial = assertSnapshot(await request(rust, snapshotPath));
  assert.deepEqual(withoutCursor(rustInitial), withoutCursor(initial));
  assert.notEqual(rustInitial.cursor, initial.cursor);
  const isPing = (frame) => frame.kind === "ping";
  const rustPing = await readWireEvent(rust, rustInitial.cursor, isPing);
  assert.deepEqual(rustPing, { frame: { kind: "ping" }, id: undefined });
  assert.equal(assertSnapshot(await request(rust, snapshotPath)).cursor, rustInitial.cursor);
  const nodePing = readWireEvent(node, changed.cursor, isPing, 25_000).then((ping) => {
    assert.deepEqual(ping, rustPing);
  });
  void nodePing.catch(() => {});
  for (const path of ["/api/bots?messages=-1", "/api/bots?tail=bad", snapshotPath]) {
    const headers = path === snapshotPath ? { origin: "https://fixture.invalid" } : {};
    const expected = await request(node, path, { headers });
    assert.ok(expected.status >= 400);
    assert.deepEqual(await request(rust, path, { headers }), expected);
  }

  const publish = async (snapshot, frame) => {
    const line = once(lines, "line", { signal: AbortSignal.timeout(5_000) });
    child.stdin.write(JSON.stringify({ snapshot: withoutCursor(snapshot), bot: frame.bot }) + "\n");
    const [ack] = await line;
    assert.match(ack, /^fixture sequence \d+$/);
  };
  await publish(changed, replayed);
  const replayedSnapshot = assertSnapshot(await request(rust, snapshotPath));
  assert.deepEqual(withoutCursor(replayedSnapshot), withoutCursor(changed));

  await checkWireReplay(node, initial.cursor, botId, replayTitle);
  await checkWireReplay(rust, rustInitial.cursor, botId, replayTitle);
  const candidate = await openSse(eventUrl(rust, rustInitial.cursor));
  t.after(() => candidate.close());
  assert.equal((await candidate.until((frame) => frame.kind === "hello")).resumed, true);
  assert.deepEqual((await candidate.until((frame) => changeFor(frame, botId, replayTitle))).bot, replayed.bot);

  await createNodeTask(liveTitle);
  const next = await oracle.until((frame) => changeFor(frame, botId, liveTitle));
  const nextSnapshot = assertSnapshot(await request(node, snapshotPath));
  await publish(nextSnapshot, next);
  const delivered = await candidate.until((frame) => changeFor(frame, botId, liveTitle));
  assert.deepEqual(delivered.bot, next.bot);
  const nodeUpdates = oracle.frames.filter((frame) => frame.kind === "bot" && frame.bot.id === botId);
  const rustUpdates = candidate.frames.filter((frame) => frame.kind === "bot");
  assert.deepEqual(rustUpdates.map(({ bot }) => bot), nodeUpdates.map(({ bot }) => bot));
  assert.deepEqual(rustUpdates.map(({ seq }) => seq), [1, 2]);
  assert.ok(replayed.seq < next.seq);
  candidate.close();
  oracle.close();

  for (const headers of [
    { origin: "https://fixture.invalid" },
    { authorization: "Bearer omb_sess_unknown" },
  ]) {
    const signal = AbortSignal.timeout(5_000);
    const expected = await fetch(eventUrl(node, initial.cursor), { headers, signal });
    const actual = await fetch(eventUrl(rust, rustInitial.cursor), { headers, signal });
    assert.ok(expected.status >= 400);
    assert.equal(actual.status, expected.status);
    assert.deepEqual(await actual.json(), await expected.json());
  }
  await checkResume(node, nextSnapshot.cursor);
  const latest = assertSnapshot(await request(rust, snapshotPath));
  assert.equal(latest.cursor, `${rustInitial.cursor.split(":")[0]}:${delivered.seq}`);
  await checkResume(rust, latest.cursor);

  for (let index = 0; index < 500; index++) {
    await publish(nextSnapshot, next);
  }
  const expired = await openSse(eventUrl(rust, rustInitial.cursor));
  t.after(() => expired.close());
  assert.deepEqual(await expired.until((frame) => frame.kind === "hello"), {
    kind: "hello",
    resumed: false,
    cursor: assertSnapshot(await request(rust, snapshotPath)).cursor,
  });
  expired.close();
  await nodePing;

  const beforeBurst = assertSnapshot(await request(rust, snapshotPath)).cursor;
  const response = await fetch(eventUrl(rust, beforeBurst), { signal: AbortSignal.timeout(20_000) });
  assert.equal(response.status, 200);
  const stalled = response.body.getReader();
  try {
    let first = "";
    while (!first.includes("\n\n")) {
      const { done, value } = await stalled.read();
      assert.equal(done, false, "stream closed before hello");
      first += Buffer.from(value).toString();
    }
    assert.match(first, /"kind":"hello"/);

    const payload = "x".repeat(512 * 1024);
    const burst = 96;
    for (let index = 0; index < burst; index++) {
      await publish(nextSnapshot, { bot: { id: botId, transportProbe: payload, index } });
    }
    const afterBurst = assertSnapshot(await request(rust, snapshotPath)).cursor;
    const previous = afterBurst.replace(/:\d+$/, `:${Number(afterBurst.split(":")[1]) - 1}`);
    const recent = await readWireEvent(rust, previous, (frame) => frame.bot?.index === burst - 1);
    assert.equal(recent.id, `id: ${afterBurst}`);
    const { frame: reset } = await readWireEvent(rust, beforeBurst, (frame) => frame.kind === "hello");
    assert.deepEqual(reset, { kind: "hello", cursor: afterBurst, resumed: false });

    const healthy = [];
    try {
      for (let index = 0; index < 15; index++) {
        healthy.push(await openSse(eventUrl(rust, afterBurst)));
      }
      const openProbe = () => fetch(eventUrl(rust, previous), { signal: AbortSignal.timeout(3_000) });
      const occupied = await openProbe();
      await occupied.body.cancel();
      assert.equal(occupied.status, 503, "all slots are in use while the client is stalled");
      const deadline = performance.now() + 12_000;
      for (;;) {
        const probe = await openProbe();
        await probe.body.cancel();
        if (probe.status === 200) break;
        assert.equal(probe.status, 503);
        assert.ok(performance.now() < deadline, "stalled client still owns a slot without reading");
        await delay(100);
      }
    } finally {
      healthy.forEach((stream) => stream.close());
    }

    let drained = 0;
    for (;;) {
      const result = await stalled.read().catch((error) => {
        assert.equal(error.cause?.code, "UND_ERR_SOCKET");
        return { done: true };
      });
      if (result.done) break;
      drained += result.value.byteLength;
      assert.ok(drained < payload.length * burst, "a stalled response must stop at the replay gap");
    }
  } finally {
    await stalled.cancel().catch(() => {});
  }
});

const releaseBinary = process.env.OMB_RUST_SSE_BIN;

for (const format of [3, 2]) {
test(`the default backend reconnects from a snapshot after a real bot profile write on format ${format}`, {
  skip: !releaseBinary, timeout: 60_000,
}, async (t) => {
  const owner = randomBytes(32).toString("base64url");
  const root = await mkdtemp(join(tmpdir(), "omb-live-events-"));
  let child;
  t.after(async () => {
    await waitForExit(child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  execFileSync(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, format === 2 ? "seed-history-inline" : "seed-http", randomUUID()], {
    env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: dirname(process.execPath) },
    timeout: 15_000,
  });
  const upstream = await launchVerificationServer({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0",
  }, undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (_config, dir) => {
    copyVerificationWorkspace(root, dir);
  });
  t.after(() => upstream.close());
  await copyFile(join(upstream.info.dataDir, "config.json"), join(root, "config.json"));
  await copyFile(join(upstream.info.dataDir, "environment-id"), join(root, "environment-id"));
  child = spawn(releaseBinary, [], {
    env: { OMB_DESKTOP_PARENT: "1", OMB_DATA_DIR: root, HOME: root, PATH: [dirname(process.execPath), "/usr/bin", "/bin"].join(delimiter) },
    stdio: ["pipe", "pipe", "inherit"],
  });
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  const lines = createInterface({ input: child.stdout });
  t.after(() => lines.close());
  const [announced] = await Promise.race([
    once(lines, "line", { signal: AbortSignal.timeout(10_000) }),
    once(child, "exit").then(([code, signal]) => assert.fail(`Rust exited before listening: ${code ?? signal}`)),
  ]);
  assert.match(announced, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  const rust = announced.split(" ").at(-1);
  const traces = [];
  for (const base of [upstream.info.url, rust]) {
    const snapshot = assertSnapshot(await request(base, snapshotPath));
    const botId = snapshot.bots[0].id;
    assert.ok(botId);
    const edit = (name) => request(base, `/api/bots/${botId}/profile`, {
      method: "PATCH",
      headers: { origin: base, "x-openmausbot-desktop-owner": owner, "content-type": "application/json" },
      body: JSON.stringify({ name }),
    });
    const beforeName = "After snapshot before reconnect";
    const first = await edit(beforeName);
    assert.equal(first.status, 200);
    const matchesFirst = (frame) => frame.kind === "bot" && frame.bot.id === botId && frame.bot.name === beforeName;
    const wire = await readWireEvent(base, snapshot.cursor, matchesFirst);
    assert.equal(wire.id, `id: ${snapshot.cursor.split(":")[0]}:${wire.frame.seq}`);
    const stream = await openSse(eventUrl(base, snapshot.cursor));
    try {
      assert.equal((await stream.until((frame) => frame.kind === "hello")).resumed, true);
      assert.deepEqual(await stream.until(matchesFirst), wire.frame);
      const afterName = "After reconnect while streaming";
      assert.equal((await edit(afterName)).status, 200);
      const live = await stream.until((frame) => frame.kind === "bot" && frame.bot.id === botId && frame.bot.name === afterName);
      assert.ok(live.seq > wire.frame.seq);
      const latest = assertSnapshot(await request(base, snapshotPath));
      assert.equal(latest.bots.find(({ id }) => id === botId).name, afterName);
      const lastSequence = Number(latest.cursor.split(":")[1]);
      await stream.until((frame) => frame.seq === lastSequence);
      await checkResume(base, latest.cursor);
      traces.push(stream.frames.filter((frame) => frame.kind === "bot").map(({ bot }) => ({ id: bot.id, name: bot.name })));
    } finally {
      stream.close();
    }
  }
  assert.deepEqual(traces[1], traces[0]);
});
}
