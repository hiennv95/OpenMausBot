import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdir, mkdtemp, writeFile } from "node:fs/promises";
import { get } from "node:http";
import { connect as tcpConnect, createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { importUpstream, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { pairReferencePhone, REFERENCE_PHONE_APP } from "../../../../verification/fixtures/mobile-direct.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { openSse } from "../../../../server/testing/sse.ts";
import { freePortBlock } from "../../../../server/testing/ports.ts";
import { verificationServerArgs, verificationServerEnvironment } from "../../../../scripts/control-omb.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";
import { http, json } from "../../../../companion/test/e2e/rig.ts";

const [{ credentialHash, keyId, psk }, { parseDescriptor }, { TRANSPORT_DIRECT }, { dial }, { SessionClosed }] = await Promise.all([
  importUpstream("companion/src/e2e/credentials.ts"),
  importUpstream("companion/src/e2e/descriptor.ts"),
  importUpstream("companion/src/e2e/noise.ts"),
  importUpstream("companion/src/e2e/phone.ts"),
  importUpstream("companion/src/e2e/session.ts"),
]);

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
const SNAPSHOT = "/api/bots?messages=200&tail=20";
const run = promisify(execFile);
const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
const JSON_HEADERS = { "content-type": "application/json" };

// T1 is pinned Node with its Companion, T2 is Rust behind Node's Companion, T3 is Rust with its own Companion.
const TOPOLOGIES = ["T1", "T2", "T3"];

async function call(server, method, path, body) {
  const response = await fetch(server.url + path, {
    method, signal: AbortSignal.timeout(5_000),
    headers: { [ownerHeader]: server.owner, origin: server.url, ...JSON_HEADERS },
    ...(body !== undefined ? { body: JSON.stringify(body) } : {}),
  });
  const text = await response.text();
  return { status: response.status, body: text ? JSON.parse(text) : null };
}

async function startServer(children, dir, owner, side, env, companionToken) {
  if (side === "node") {
    const port = await freePortBlock([0, 1]);
    const environment = verificationServerEnvironment({
      OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", OMB_VERIFY_LOOPBACK_ONLY: "1",
      OMB_TEST_DESKTOP_COMPANION_TOKEN: companionToken,
    }, dir, port);
    const source = upstreamPath(".");
    const child = spawn(process.execPath, verificationServerArgs(environment, source), { cwd: source, env: environment, stdio: ["ignore", "ignore", "inherit"] });
    children.push(child);
    const url = `http://127.0.0.1:${port}`;
    await waitFor(async () => {
      assert.equal(child.exitCode, null, "pinned Node exited before serving the workspace");
      return (await fetch(url + "/api/health", { signal: AbortSignal.timeout(1_000) }).then((r) => r.json(), () => null))?.pid === child.pid;
    }, 20_000);
    return { child, url, owner };
  }
  const child = spawn(binary, [], { stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: dir, OMB_DESKTOP_PARENT: "1", ...env } });
  children.push(child);
  const stdout = createInterface({ input: child.stdout });
  child.once("close", () => stdout.close());
  const [line] = await Promise.race([
    once(stdout, "line", { signal: AbortSignal.timeout(10_000) }),
    once(child, "exit").then(([code, signal]) => assert.fail(`Rust exited before listening: ${code ?? signal}`)),
  ]);
  const url = line.split(" ").at(-1);
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner, companionToken }) + "\n");
  await waitFor(async () => (await call({ url, owner }, "GET", "/api/auth/session")).status === 200, 3_000);
  return { child, url, owner };
}

async function rig(t, topology, { reply, cadence }) {
  const side = topology === "T1" ? "node" : "rust";
  const root = await mkdtemp(join(tmpdir(), `omb-revoke-${topology}-`));
  const children = [];
  const closers = [];
  t.after(async () => {
    closers.forEach((close) => close());
    await Promise.all(children.map((child) => waitForExit(child, { signal: "SIGTERM" })));
    await removeTempDir(root);
  });
  const dir = join(root, "workspace");
  await mkdir(dir);
  const { stdout } = await run(process.execPath, [
    upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), dir, "seed-http", randomUUID(),
  ], { env: { HOME: dir, OMB_DATA_DIR: dir, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 20_000 });
  await writeFile(join(dir, "environment-id"), randomUUID());
  const { bot, active: thread } = JSON.parse(stdout.trim().split("\n").at(-1));
  const cli = join(root, "claude");
  const executable = [process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(quote).join(" ");
  await writeFile(cli, [
    "#!/bin/sh",
    "export FAKE_CLAUDE_MODE=happy FAKE_CLAUDE_TOOL_CALLS='[]'",
    `export FAKE_CLAUDE_STREAM_CADENCE=${cadence}`,
    `export FAKE_CLAUDE_REPLIES=${quote(JSON.stringify([reply]))}`,
    `exec ${executable} "$@"`,
    "",
  ].join("\n"), { mode: 0o700 });
  await writeFile(join(dir, "config.json"), JSON.stringify({
    instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } },
  }));
  await mkdir(join(dir, "tmp"), { recursive: true });
  const owner = randomBytes(32).toString("base64url");
  const companionToken = randomBytes(32).toString("base64url");
  const companionDir = join(root, "companion");
  if (side === "rust") await run(process.execPath, [
    upstreamPath("backend/rust/tests/fixtures/companion-direct.mjs"), "seed-local",
  ], { env: { HOME: root, OMB_COMPANION_DIR: companionDir }, timeout: 10_000 });
  const api = await startServer(children, dir, owner, side, {
    OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: process.env.PATH, OMB_COMPANION_DIR: companionDir,
  }, companionToken);
  const desktop = await openSse(api.url + "/api/events?frames=thread", { [ownerHeader]: owner, "sec-fetch-site": "same-origin" });
  closers.push(() => desktop.close());
  await desktop.until((frame) => frame.kind === "hello");

  let invite;
  let revoke;
  let wsBase;
  let first;
  if (topology === "T3") {
    wsBase = api.url.replace(/^http:/, "ws:");
    invite = async () => {
      const invitation = await call(api, "POST", "/api/companion/pairing");
      assert.equal(invitation.status, 201);
      return invitation.body;
    };
    revoke = async (id) => {
      const response = await fetch(`${api.url}/api/companion/devices/${id}`, {
        method: "DELETE", headers: { [ownerHeader]: owner, origin: api.url }, signal: AbortSignal.timeout(5_000),
      });
      await response.arrayBuffer();
      assert.ok(response.status === 200 || response.status === 204, `revoke answered ${response.status}`);
    };
  } else {
    const phone = await pairReferencePhone(t, api.url, companionToken);
    wsBase = phone.plain.replace(/^http:/, "ws:");
    first = { token: phone.token, id: phone.device.id };
    invite = async () => {
      const invitation = await phone.control("/pairing", "POST");
      assert.equal(invitation.status, 201);
      return invitation.json();
    };
    revoke = async (id) => {
      const response = await phone.control(`/devices/${id}`, "DELETE");
      assert.equal(response.status, 200);
      await response.arrayBuffer();
    };
  }
  const invitation = await invite();
  const remoteStatic = parseDescriptor(invitation.e2e.descriptor).transportKey;
  const connect = (token, base = wsBase) => dial({
    url: base + "/v1/e2e", transportByte: TRANSPORT_DIRECT, remoteStatic,
    psk: psk(credentialHash(token), keyId(remoteStatic)), app: REFERENCE_PHONE_APP,
  });
  const pair = async (name, redeem) => {
    const session = await connect(redeem);
    try {
      const paired = await http(session, "POST", "/api/pair", { headers: JSON_HEADERS, body: JSON.stringify({ credential: redeem, deviceName: name }) });
      assert.equal(paired.status, 201, paired.body.toString());
      const { token, device } = json(paired);
      return { token, id: device.id };
    } finally {
      session.shutdown();
    }
  };
  const devices = [];
  if (first) devices.push(first, await pair("Other phone", invitation.token));
  else {
    devices.push(await pair("Reference phone", invitation.token));
    devices.push(await pair("Other phone", (await invite()).token));
  }
  return { api, bot, thread, desktop, devices, connect, revoke, wsBase, closers };
}

// The fixture's openEvents gives up after 5 s; a reply here streams for longer.
async function openEvents(session, token, cursor) {
  const req = get({
    host: "companion", path: "/api/events?frames=thread",
    headers: { authorization: `Bearer ${token}`, "last-event-id": cursor },
    createConnection: () => session.openStream(),
  });
  try {
    const [response] = await once(req, "response");
    assert.equal(response.statusCode, 200);
    req.on("error", () => {});
    return { req, response };
  } catch (error) {
    req.destroy();
    throw error;
  }
}

function collect(response) {
  const seen = [];
  const outcome = { ended: undefined };
  let buffer = "";
  response.setEncoding("utf8");
  response.on("data", (chunk) => {
    buffer += chunk;
    let end;
    while ((end = buffer.indexOf("\n\n")) >= 0) {
      const fields = buffer.slice(0, end).split("\n");
      buffer = buffer.slice(end + 2);
      const data = fields.find((line) => line.startsWith("data: "));
      if (data) seen.push({ id: fields.find((line) => line.startsWith("id: "))?.slice(4), frame: JSON.parse(data.slice(6)) });
    }
  });
  response.on("error", () => {});
  outcome.closed = new Promise((resolve) => response.once("close", () => {
    outcome.ended = response.complete ? "end" : "aborted";
    resolve(outcome.ended);
  }));
  return { seen, outcome };
}

const within = (promise, label) => Promise.race([
  promise, new Promise((_, reject) => setTimeout(() => reject(new Error(`${label} did not happen within 5 s`)), 5_000).unref()),
]);
const isDelta = ({ frame }) => frame.kind === "runtime" && frame.event.type === "content.delta" && frame.event.streamKind === "assistant_text";
const isCompleted = ({ frame }) => frame.kind === "runtime" && frame.event.type === "turn.completed";
const deltaText = (seen) => seen.filter(isDelta).map(({ frame }) => frame.event.delta).join("");

async function startTurn(r, session, token) {
  const sent = await http(session, "POST", `/api/bots/${r.bot}/messages`, {
    token, headers: JSON_HEADERS, body: JSON.stringify({ threadId: r.thread, text: "Stream to this phone.", sendId: randomUUID() }),
  });
  assert.equal(sent.status, 202, sent.body.toString());
}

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
