import assert from "node:assert/strict";
import http from "node:http";
import { test } from "node:test";
import WebSocket from "ws";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";
import { pairSession, startPair } from "./event-stream-rig.mjs";

const wsUrl = (server, query = "") => `${server.url.replace("http:", "ws:")}/api/events${query}`;

/** Opens /api/events as a WebSocket client; resolves with what the handshake and the first moments gave. */
function open(server, { query = "frames=thread&window=1", headers = {} } = {}) {
  return new Promise((resolve) => {
    const socket = new WebSocket(wsUrl(server, query ? `?${query}` : ""), { headers });
    const seen = { socket, messages: [], closed: null, status: null, opened: false };
    socket.on("unexpected-response", (_request, response) => {
      let body = "";
      if (response.statusCode === 200) {
        response.destroy();
        return resolve({ ...seen, status: 200, body });
      }
      response.on("data", (chunk) => { body += chunk; });
      response.on("end", () => resolve({ ...seen, status: response.statusCode, body }));
    });
    socket.on("error", () => {});
    socket.on("open", () => { seen.opened = true; resolve(seen); });
    socket.on("message", (data, binary) => seen.messages.push({ binary, text: data.toString() }));
    socket.on("close", (code, reason) => { seen.closed = { code, reason: reason.toString() }; });
  });
}

const frames = (seen) => seen.messages.map(({ text }) => JSON.parse(text));
const normalise = (message, base) => {
  const text = JSON.stringify(message)
    .replace(/[0-9a-f]{8,32}:(\d+)/g, (_, seq) => `E:${Number(seq) - base}`)
    .replace(/"seq":(\d+)/g, (_, seq) => `"seq":${Number(seq) - base}`);
  return JSON.parse(text);
};

test("a browser's cookie session receives the stream over a WebSocket exactly as pinned Node sends it", { timeout: 60_000 }, async (t) => {
  const pair = await startPair(t);
  const results = new Map();
  for (const server of pair.servers) {
    const outcome = {};
    for (const scopes of [["client"], ["admin", "client"]]) {
      const session = await pairSession(server, scopes);
      const cursor = await server.cursor();
      const base = Number(cursor.split(":")[1]);
      const live = await open(server, { query: `frames=thread&window=1&since=${encodeURIComponent(cursor)}`, headers: { origin: server.url, cookie: session.cookie } });
      t.after(() => live.socket.terminate());
      assert.equal(live.opened, true, `${server.name}: ${live.status} ${live.body}`);
      await server.edit(`Socket ${scopes.length} a`);
      await server.edit(`Socket ${scopes.length} b`);
      await waitFor(() => live.messages.length >= 5, 10_000);
      const replay = await open(server, { query: `frames=thread&since=${encodeURIComponent(cursor)}`, headers: { origin: server.url, cookie: session.cookie } });
      t.after(() => replay.socket.terminate());
      await waitFor(() => replay.messages.length >= 5, 10_000);
      outcome[scopes.join("+")] = { live: frames(live).map((m) => normalise(m, base)), replay: frames(replay).map((m) => normalise(m, base)) };
    }
    results.set(server.name, outcome);
  }
  assert.deepEqual(results.get("rust"), results.get("node"));
  const hello = results.get("node").client.live[0];
  assert.equal(hello.frame.kind, "hello");
  assert.equal(hello.id, undefined);
});

test("only a cookie session from the server's own page may open the WebSocket, as on pinned Node", { timeout: 60_000 }, async (t) => {
  const pair = await startPair(t);
  const results = new Map();
  for (const server of pair.servers) {
    const cookie = await pairSession(server, ["client"]);
    const bearer = await pairSession(server, ["client"], { cookie: false });
    const ticket = await (await fetch(`${server.url}/api/auth/stream-ticket`, { method: "POST", headers: { authorization: `Bearer ${bearer.token}`, "x-forwarded-for": "192.0.2.42", "content-type": "application/json" }, body: "{}" })).json();
    const own = { origin: server.url };
    const owner = { "x-openmausbot-desktop-owner": server.owner };
    const cases = {
      cookieOwnPage: { headers: { ...own, cookie: cookie.cookie } },
      cookieUpperCaseOrigin: { headers: { origin: server.url.toUpperCase(), cookie: cookie.cookie } },
      cookieNoOrigin: { headers: { cookie: cookie.cookie } },
      cookieForeignOrigin: { headers: { origin: "http://example.invalid", cookie: cookie.cookie } },
      cookieForeignPort: { headers: { origin: "http://127.0.0.1:9", cookie: cookie.cookie } },
      cookieNullOrigin: { headers: { origin: "null", cookie: cookie.cookie } },
      cookieForwardedHttps: { headers: { ...own, "x-forwarded-proto": "https", cookie: cookie.cookie } },
      bearer: { headers: { ...own, authorization: `Bearer ${bearer.token}` } },
      bearerNoOrigin: { headers: { authorization: `Bearer ${bearer.token}` } },
      ticket: { query: `frames=thread&ticket=${encodeURIComponent(ticket.ticket)}`, headers: own },
      ticketWithCookie: { query: `frames=thread&ticket=${encodeURIComponent("omb_tick_" + "0".repeat(32))}`, headers: { ...own, cookie: cookie.cookie } },
      desktopOwner: { headers: { ...own, ...owner } },
      desktopOwnerNoOrigin: { headers: owner },
      anonymous: { headers: own },
      unknownCookie: { headers: { ...own, cookie: cookie.cookie.replace(/=.*/, "=unknown") } },
      unknownBearer: { headers: { ...own, authorization: "Bearer omb_sess_unknown" } },
      cookieAndDesktopOwner: { headers: { ...own, ...owner, cookie: cookie.cookie } },
      sseHeaderOnly: { headers: { ...own, cookie: cookie.cookie, "sec-websocket-key": "" } },
    };
    const outcome = {};
    for (const [name, { query, headers }] of Object.entries(cases)) {
      const seen = await open(server, { query, headers });
      outcome[name] = { status: seen.opened ? 101 : seen.status, body: seen.body };
      seen.socket.terminate();
    }
    results.set(server.name, outcome);
  }
  const different = Object.keys(results.get("node")).filter((name) => JSON.stringify(results.get("rust")[name]) !== JSON.stringify(results.get("node")[name]));
  assert.deepEqual(different.map((name) => `${name}: node ${JSON.stringify(results.get("node")[name])} rust ${JSON.stringify(results.get("rust")[name])}`), []);
  assert.equal(results.get("node").cookieOwnPage.status, 101);
  assert.equal(results.get("node").bearer.status, 403);
});

const closed = (seen, ms = 10_000) => waitFor(() => seen.closed !== null, ms).then(() => seen.closed);
const live = async (server, scopes = ["client"]) => {
  const session = await pairSession(server, scopes);
  const seen = await open(server, { headers: { origin: server.url, cookie: session.cookie } });
  assert.equal(seen.opened, true, `${server.name}: ${seen.status}`);
  await waitFor(() => seen.messages.length > 0, 5_000);
  return { seen, session };
};

test("what a client sends to the WebSocket ends it as on pinned Node", { timeout: 60_000 }, async (t) => {
  const pair = await startPair(t);
  const results = new Map();
  for (const server of pair.servers) {
    const outcome = {};
    for (const [name, send] of Object.entries({
      text: (socket) => socket.send("x"),
      binary: (socket) => socket.send(Buffer.from([1, 2, 3])),
      empty: (socket) => socket.send(""),
      exactLimit: (socket) => socket.send("y".repeat(128)),
      overLimit: (socket) => socket.send("y".repeat(129)),
      large: (socket) => socket.send("y".repeat(70_000)),
      closeFrame: (socket) => socket.close(1000, "bye"),
      closeCustom: (socket) => socket.close(4001, "custom"),
    })) {
      const { seen } = await live(server);
      t.after(() => seen.socket.terminate());
      send(seen.socket);
      outcome[name] = await closed(seen).catch(() => "still open");
    }
    const { seen } = await live(server);
    t.after(() => seen.socket.terminate());
    const pong = new Promise((resolve) => seen.socket.once("pong", (data) => resolve(data.toString())));
    seen.socket.ping("beat");
    outcome.pong = await pong;
    await server.edit("Still here");
    await waitFor(() => seen.messages.length >= 2, 5_000);
    outcome.openAfterPing = seen.closed;
    results.set(server.name, outcome);
  }
  assert.deepEqual(results.get("rust"), results.get("node"));
});

test("a session ended while the WebSocket is open closes it and a refreshed heartbeat arrives, as on pinned Node", { timeout: 90_000 }, async (t) => {
  const pair = await startPair(t);
  const results = new Map();
  for (const server of pair.servers) {
    const { seen, session } = await live(server);
    t.after(() => seen.socket.terminate());
    await waitFor(() => frames(seen).some((message) => message.frame.kind === "ping"), 25_000);
    const ping = frames(seen).find((message) => message.frame.kind === "ping");
    const revoke = await fetch(`${server.url}/api/auth/sessions/${session.id}`, { method: "DELETE", headers: { origin: server.url, "x-openmausbot-desktop-owner": server.owner } });
    assert.equal(revoke.status, 200, await revoke.text());
    const end = await closed(seen, 25_000);
    results.set(server.name, { ping, end });
  }
  assert.deepEqual(results.get("rust"), results.get("node"));
  assert.deepEqual(results.get("node").ping, { frame: { kind: "ping" } });
});

test("a WebSocket client that stops reading is cut loose and starts over when it reconnects, as on pinned Node", { timeout: 180_000 }, async (t) => {
  const pair = await startPair(t);
  const results = new Map();
  for (const server of pair.servers) {
    const session = await pairSession(server, ["client"]);
    const headers = { origin: server.url, cookie: session.cookie };
    const before = await server.cursor();
    const stalled = await open(server, { query: `frames=thread&since=${encodeURIComponent(before)}`, headers });
    t.after(() => stalled.socket.terminate());
    await waitFor(() => stalled.messages.length > 0, 5_000);
    stalled.socket._socket.pause();
    const healthy = await open(server, { query: `frames=thread&since=${encodeURIComponent(before)}`, headers });
    t.after(() => healthy.socket.terminate());
    for (let index = 0; index < 400; index++) await server.edit({ soul: String(index).padEnd(24_000, "y") });
    const latest = Number((await server.cursor()).split(":")[1]);
    await waitFor(() => frames(healthy).some((message) => message.id?.endsWith(`:${latest}`)), 30_000);
    stalled.socket._socket.resume();
    const end = await closed(stalled, 30_000);
    const last = frames(stalled).filter((message) => message.id).at(-1);
    const again = await open(server, { query: "frames=thread", headers: { ...headers } });
    results.set(server.name, {
      cutBeforeTheLatest: !last?.id.endsWith(`:${latest}`),
      end,
      healthyGotEverything: frames(healthy).filter((message) => message.id).length === 800,
      resumed: await (async () => {
        const reconnect = await open(server, { query: `frames=thread&since=${encodeURIComponent(last.id)}`, headers });
        await waitFor(() => reconnect.messages.length > 0, 5_000);
        t.after(() => reconnect.socket.terminate());
        return frames(reconnect)[0].frame.resumed;
      })(),
    });
    again.socket.terminate();
  }
  assert.deepEqual(results.get("rust"), results.get("node"));
  assert.deepEqual(results.get("node").resumed, false);
});

test("stopping the server ends an open WebSocket the same way as on pinned Node", { timeout: 60_000 }, async (t) => {
  const pair = await startPair(t);
  const results = new Map();
  for (const server of pair.servers) {
    const { seen } = await live(server);
    t.after(() => seen.socket.terminate());
    await server.stop();
    results.set(server.name, await closed(seen, 15_000));
  }
  assert.deepEqual(results.get("rust"), results.get("node"));
});

test("a handshake that is not a valid WebSocket one is refused as on pinned Node", { timeout: 60_000 }, async (t) => {
  const pair = await startPair(t);
  const results = new Map();
  for (const server of pair.servers) {
    const session = await pairSession(server, ["client"]);
    const own = { origin: server.url, cookie: session.cookie, connection: "Upgrade", upgrade: "websocket", "sec-websocket-key": "dGhlIHNhbXBsZSBub25jZQ==", "sec-websocket-version": "13" };
    const cases = {
      noKey: { ...own, "sec-websocket-key": undefined },
      shortKey: { ...own, "sec-websocket-key": "abc" },
      oldVersion: { ...own, "sec-websocket-version": "12" },
      noVersion: { ...own, "sec-websocket-version": undefined },
      otherUpgrade: { ...own, upgrade: "h2c" },
      upperUpgrade: { ...own, upgrade: "WebSocket" },
      noConnectionUpgrade: { ...own, connection: "keep-alive" },
      mixedConnection: { ...own, connection: "keep-alive, Upgrade" },
      subprotocol: { ...own, "sec-websocket-protocol": "a, b" },
      emptyProtocol: { ...own, "sec-websocket-protocol": "a,,b" },
      repeatedProtocol: { ...own, "sec-websocket-protocol": "a, a" },
      badProtocol: { ...own, "sec-websocket-protocol": "a b" },
      extensions: { ...own, "sec-websocket-extensions": "permessage-deflate" },
    };
    const outcome = {};
    for (const [name, headers] of Object.entries(cases)) {
      outcome[name] = await new Promise((resolve) => {
        const request = http.get(`${server.url}/api/events?frames=thread`, { headers: Object.fromEntries(Object.entries(headers).filter(([, value]) => value !== undefined)) });
        request.on("response", (response) => {
          if (response.statusCode === 200) {
            response.destroy();
            return resolve({ status: 200, type: response.headers["content-type"] });
          }
          let body = "";
          response.on("data", (chunk) => { body += chunk; });
          response.on("end", () => resolve({ status: response.statusCode, version: response.headers["sec-websocket-version"], type: response.headers["content-type"], length: response.headers["content-length"], connection: response.headers.connection, body }));
        });
        request.on("upgrade", (response, socket) => {
          socket.destroy();
          resolve({ status: response.statusCode, protocol: response.headers["sec-websocket-protocol"], extensions: response.headers["sec-websocket-extensions"] });
        });
        request.on("error", (error) => resolve({ error: error.code }));
      });
    }
    results.set(server.name, outcome);
  }
  assert.deepEqual(results.get("rust"), results.get("node"));
});
