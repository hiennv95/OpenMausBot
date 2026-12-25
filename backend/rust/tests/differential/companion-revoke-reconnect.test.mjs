import assert from "node:assert/strict";
import { once } from "node:events";
import { connect as tcpConnect, createServer } from "node:net";
import { test } from "node:test";
import { importUpstream } from "../../../../verification/upstream-source.mjs";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";
import { http, json } from "../../../../companion/test/e2e/rig.ts";
import {
  call, collect, deltaText, isCompleted, isDelta, JSON_HEADERS, openEvents, rig, SNAPSHOT, startTurn, TOPOLOGIES, within,
} from "./companion-rig.mjs";

const { SessionClosed } = await importUpstream("companion/src/e2e/session.ts");

test("revoking a phone while it receives a streamed reply ends its stream and leaves everything else running", {
  skip: process.platform === "win32", timeout: 180_000,
}, async (t) => {
  const reply = "Revoked phones must never see this sentence arrive piece by piece. ".repeat(4).trim();
  const results = {};
  for (const topology of TOPOLOGIES) {
    const r = await rig(t, topology, { reply, cadence: "6:100" });
    const [a, b] = r.devices;
    const sessionA = await r.connect(a.token);
    const sessionB = await r.connect(b.token);
    const snapshot = await http(sessionA, "GET", SNAPSHOT, { token: a.token });
    assert.equal(snapshot.status, 200, snapshot.body.toString());
    const { cursor } = json(snapshot);
    const streamA = await openEvents(sessionA, a.token, cursor);
    const streamB = await openEvents(sessionB, b.token, cursor);
    t.after(() => { streamA.req.destroy(); streamB.req.destroy(); });
    const phoneA = collect(streamA.response);
    const phoneB = collect(streamB.response);

    await startTurn(r, sessionB, b.token);
    await waitFor(async () => phoneA.seen.some(isDelta) && phoneB.seen.some(isDelta), 8_000).catch((error) => {
      t.diagnostic(JSON.stringify({ topology, a: phoneA.seen.map(({ frame }) => frame.event?.type ?? frame.kind), b: phoneB.seen.map(({ frame }) => frame.event?.type ?? frame.kind) }));
      throw error;
    });
    await r.revoke(a.id);
    assert.equal(await within(sessionA.closed, "the revoked session closing"), 4001);
    const endA = await within(phoneA.outcome.closed, "the revoked stream ending");
    const atClose = phoneA.seen.length;

    const completed = await r.desktop.until((frame) => frame.kind === "runtime" && frame.event.type === "turn.completed" && frame.event.threadId === r.thread);
    await waitFor(async () => phoneB.seen.some(isCompleted), 8_000).catch((error) => {
      t.diagnostic(JSON.stringify({ topology, b: phoneB.seen.map(({ frame }) => frame.event?.type ?? frame.kind), ended: phoneB.outcome.ended }));
      throw error;
    });
    const textA = deltaText(phoneA.seen);
    const rejected = await r.connect(a.token).then(() => "connected", (error) => error instanceof SessionClosed ? `closed ${error.code}` : String(error));
    const stillB = await http(sessionB, "GET", SNAPSHOT, { token: b.token });
    const otherDevice = await r.connect(b.token).then((s) => { s.shutdown(); return "connected"; }, String);
    const history = await call(r.api, "GET", `/api/threads/${r.thread}/messages`);
    results[topology] = {
      closeCode: 4001,
      removedNotice: sessionA.removed,
      streamEnded: endA,
      partialOnly: textA.length > 0 && textA.length < reply.length && reply.startsWith(textA),
      nothingAfterClose: phoneA.seen.length === atClose,
      completionReachedRevoked: phoneA.seen.some(isCompleted),
      newConnectionAfter: rejected,
      turnOk: completed.event.ok,
      otherStreamText: deltaText(phoneB.seen) === reply,
      otherSnapshot: stillB.status, otherReconnect: otherDevice,
      saved: history.body.messages.filter((row) => row.text === reply).length,
    };
    t.diagnostic(JSON.stringify({ topology, ...results[topology] }));
    sessionB.shutdown();
  }
  assert.deepEqual(results.T1, {
    closeCode: 4001, removedNotice: true, streamEnded: results.T1.streamEnded, partialOnly: true, nothingAfterClose: true,
    completionReachedRevoked: false,
    newConnectionAfter: "closed 4001", turnOk: true, otherStreamText: true, otherSnapshot: 200, otherReconnect: "connected", saved: 1,
  });
  assert.deepEqual(results.T2, results.T1);
  assert.deepEqual(results.T3, results.T1);
});

test("a phone whose network drops mid-stream gets every missed event once, in order, and can still Stop", {
  skip: process.platform === "win32", timeout: 180_000,
}, async (t) => {
  const reply = "A phone that changes network keeps its place in this reply. ".repeat(8).trim();
  const results = {};
  for (const topology of TOPOLOGIES) {
    const r = await rig(t, topology, { reply, cadence: "8:100" });
    const [a, b] = r.devices;
    const port = Number(new URL(r.wsBase.replace(/^ws:/, "http:")).port);
    const sockets = new Set();
    const relay = createServer((client) => {
      const upstream = tcpConnect(port, "127.0.0.1");
      for (const socket of [client, upstream]) {
        sockets.add(socket);
        socket.on("error", () => {});
        socket.once("close", () => sockets.delete(socket));
      }
      client.pipe(upstream);
      upstream.pipe(client);
    });
    relay.listen(0, "127.0.0.1");
    await once(relay, "listening");
    r.closers.push(() => { sockets.forEach((socket) => socket.destroy()); relay.close(); });
    const lossy = `ws://127.0.0.1:${relay.address().port}`;

    const sessionA = await r.connect(a.token, lossy);
    const sessionB = await r.connect(b.token);
    const snapshot = await http(sessionA, "GET", SNAPSHOT, { token: a.token });
    assert.equal(snapshot.status, 200, snapshot.body.toString());
    const { cursor } = json(snapshot);
    const streamA = await openEvents(sessionA, a.token, cursor);
    const streamB = await openEvents(sessionB, b.token, cursor);
    t.after(() => { streamA.req.destroy(); streamB.req.destroy(); });
    const phoneA = collect(streamA.response);
    const phoneB = collect(streamB.response);

    await startTurn(r, sessionB, b.token);
    const { event: started } = (await waitFor(async () => phoneA.seen.find(({ frame }) => frame.kind === "runtime" && frame.event.type === "turn.started"), 8_000)).frame;
    await waitFor(async () => phoneA.seen.filter(isDelta).length >= 2, 8_000);
    sockets.forEach((socket) => socket.resetAndDestroy?.() ?? socket.destroy());
    const dropped = await phoneA.outcome.closed;
    const lastId = phoneA.seen.filter(({ id }) => id).at(-1).id;
    const beforeDrop = phoneA.seen.length;
    await waitFor(async () => phoneB.seen.length >= beforeDrop + 3, 8_000);
    const missedWhileAway = phoneB.seen.length - beforeDrop;

    const resumed = await r.connect(a.token);
    const reconnected = await openEvents(resumed, a.token, lastId);
    t.after(() => reconnected.req.destroy());
    const phoneAfter = collect(reconnected.response);
    await waitFor(async () => phoneAfter.seen.length >= missedWhileAway, 8_000);
    const stopped = await http(resumed, "POST", `/api/bots/${r.bot}/interrupt`, {
      token: a.token, headers: JSON_HEADERS, body: JSON.stringify({ threadId: r.thread, turnId: started.turnId }),
    });
    await waitFor(async () => phoneAfter.seen.some(isCompleted) && phoneB.seen.some(isCompleted), 8_000);
    const completed = phoneAfter.seen.find(isCompleted);

    const idsA = [...phoneA.seen, ...phoneAfter.seen].filter(({ id }) => id).map(({ id }) => id);
    const idsB = phoneB.seen.filter(({ id }) => id).map(({ id }) => id);
    const upto = (ids) => ids.slice(0, ids.indexOf(completed.id) + 1);
    const hello = phoneAfter.seen[0].frame;
    results[topology] = {
      dropEndedAbruptly: dropped,
      hello: { kind: hello.kind, resumed: hello.resumed },
      missedSomething: missedWhileAway >= 3,
      noDuplicate: new Set(idsA).size === idsA.length,
      sameEventsInOrder: JSON.stringify(upto(idsA)) === JSON.stringify(upto(idsB)),
      stop: { status: stopped.status, body: json(stopped) },
      stopReason: completed.frame.event.stopReason,
    };
    t.diagnostic(JSON.stringify({ topology, missedWhileAway, ...results[topology] }));
    resumed.shutdown();
    sessionB.shutdown();
  }
  assert.deepEqual(results.T1, {
    dropEndedAbruptly: "aborted", hello: { kind: "hello", resumed: true }, missedSomething: true, noDuplicate: true,
    sameEventsInOrder: true, stop: { status: 200, body: { ok: true } }, stopReason: "interrupted",
  });
  assert.deepEqual(results.T2, results.T1);
  assert.deepEqual(results.T3, results.T1);
});
