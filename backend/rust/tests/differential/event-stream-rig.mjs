import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import http from "node:http";
import net from "node:net";
import { copyFile, mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { delimiter, dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { copyVerificationWorkspace, launchVerificationServer, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";

export const snapshotPath = "/api/bots?messages=200&tail=20";

/** Pinned Node and the default Rust binary on copies of one seeded workspace, each reachable as a "server" with an owner. */
export async function startPair(t, { seed = "seed-http", extra = [], rustEnv = {} } = {}) {
  const binary = process.env.OMB_RUST_SSE_BIN;
  assert.ok(binary, "OMB_RUST_SSE_BIN is not set");
  const owner = randomBytes(32).toString("base64url");
  const root = await mkdtemp(join(tmpdir(), "omb-event-stream-"));
  let child;
  t.after(async () => {
    await waitForExit(child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  execFileSync(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, seed, randomUUID(), ...extra], {
    env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: dirname(process.execPath) },
    timeout: 30_000,
  });
  const upstream = await launchVerificationServer({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0",
  }, undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (_config, dir) => {
    copyVerificationWorkspace(root, dir);
  });
  t.after(() => upstream.close());
  await copyFile(join(upstream.info.dataDir, "config.json"), join(root, "config.json"));
  await copyFile(join(upstream.info.dataDir, "environment-id"), join(root, "environment-id"));
  child = spawn(binary, [], {
    env: {
      OMB_DESKTOP_PARENT: "1", OMB_DATA_DIR: root, HOME: root,
      PATH: [dirname(process.execPath), "/usr/bin", "/bin"].join(delimiter),
      ...rustEnv,
    },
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
  const servers = [];
  const stops = { node: () => upstream.close(), rust: () => waitForExit(child, { signal: "SIGTERM" }) };
  for (const [name, url, dataDir] of [["node", upstream.info.url, upstream.info.dataDir], ["rust", announced.split(" ").at(-1), root]]) {
    const server = { name, url, owner, dataDir, stop: stops[name] };
    const snapshot = await (await fetch(url + snapshotPath)).json();
    server.botId = snapshot.bots[0].id;
    server.epoch = snapshot.cursor.split(":")[0];
    server.cursor = async () => (await (await fetch(url + snapshotPath)).json()).cursor;
    server.edit = async (profile) => {
      const response = await fetch(`${url}/api/bots/${server.botId}/profile`, {
        method: "PATCH",
        headers: { origin: url, "x-openmausbot-desktop-owner": owner, "content-type": "application/json" },
        body: JSON.stringify(typeof profile === "string" ? { name: profile } : profile),
      });
      assert.equal(response.status, 200, await response.text());
    };
    servers.push(server);
  }
  return { node: servers[0], rust: servers[1], servers };
}

export function parseFrames(text) {
  const frames = [];
  for (const block of text.split("\n\n")) {
    const lines = block.split("\n");
    const data = lines.find((line) => line.startsWith("data: "));
    if (!data) continue;
    frames.push({ ...JSON.parse(data.slice(6)), eventId: lines.find((line) => line.startsWith("id: "))?.slice(4) });
  }
  return frames;
}

let markers = 0;

function open(server, path, headers) {
  return new Promise((resolve, reject) => {
    const request = http.get(`${server.url}${path}`, { headers }, resolve);
    request.once("error", reject);
    request.setTimeout(10_000, () => request.destroy(new Error("no response")));
  });
}

/** Opens a stream, then makes a change of its own: what arrives before that change is hello and the replay. */
export async function connect(server, { query = "", headers = {}, path = "/api/events?frames=thread" } = {}) {
  const response = await open(server, `${path}${query}`, headers);
  response.setEncoding("utf8");
  if (response.statusCode !== 200) {
    let body = "";
    for await (const chunk of response) body += chunk;
    return { status: response.statusCode, body, frames: [] };
  }
  const marker = `Marker ${++markers}`;
  let text = "";
  let frames = [];
  let edited = false;
  try {
    for await (const chunk of response) {
      text += chunk;
      frames = parseFrames(text.slice(0, text.lastIndexOf("\n\n") + 2));
      if (frames.length && !edited) {
        edited = true;
        await server.edit(marker);
      }
      if (frames.some((frame) => frame.bot?.name === marker)) break;
    }
  } finally {
    response.destroy();
  }
  assert.ok(frames.some((frame) => frame.bot?.name === marker), "stream closed before the marker");
  const [hello, ...rest] = frames;
  return { status: 200, frames, hello, replayed: rest.filter((frame) => frame.kind !== "ping" && !frame.bot?.name?.startsWith("Marker ")) };
}

/** A client that has read hello and then stops reading, until `catchUp`. */
export async function stall(server, since) {
  const url = new URL(server.url);
  const socket = net.connect(Number(url.port), url.hostname);
  socket.on("error", () => {});
  socket.write(`GET /api/events?frames=thread&since=${encodeURIComponent(since)} HTTP/1.1\r\nHost: ${url.host}\r\n\r\n`);
  let text = "";
  await new Promise((resolve) => {
    const onData = (chunk) => {
      text += chunk.toString("latin1");
      if (!text.includes('"kind":"hello"')) return;
      socket.off("data", onData);
      socket.pause();
      resolve();
    };
    socket.on("data", onData);
  });
  return {
    close: () => socket.destroy(),
    /** Reads on until the frame with sequence `last` has arrived or the response has ended. */
    catchUp(last) {
      return new Promise((resolve) => {
        const ids = () => [...text.matchAll(/\nid: ([\w-]+:(\d+))\n/g)].map((match) => ({ id: match[1], seq: Number(match[2]) }));
        let ended = false;
        const settle = () => {
          const seen = ids();
          if (!ended && seen.at(-1)?.seq !== last && !text.endsWith("0\r\n\r\n")) return;
          socket.off("data", onData);
          resolve({ seen, ended: seen.at(-1)?.seq !== last, lastId: seen.at(-1)?.id });
        };
        const onData = (chunk) => {
          text += chunk.toString("latin1");
          settle();
        };
        socket.on("data", onData);
        socket.once("close", () => { ended = true; settle(); });
        socket.resume();
        settle();
      });
    },
  };
}

const desktopHeaders = (server) => ({ origin: server.url, "x-openmausbot-desktop-owner": server.owner, "content-type": "application/json" });
const remote = { "x-forwarded-for": "192.0.2.42", "content-type": "application/json" };

/** A paired session: `cookie` is the browser's, `token` the phone's bearer, `id` the session's. */
export async function pairSession(server, scopes, { cookie = true } = {}) {
  const invite = await fetch(`${server.url}/api/auth/pairing`, { method: "POST", headers: desktopHeaders(server), body: JSON.stringify({ scopes }) });
  assert.equal(invite.status, 200, await invite.clone().text());
  const paired = await fetch(`${server.url}/api/auth/pair`, {
    method: "POST", headers: remote,
    body: JSON.stringify({ code: (await invite.json()).code, label: "Socket probe", cookie, attemptId: randomUUID() }),
  });
  assert.equal(paired.status, 200, await paired.clone().text());
  const body = await paired.json();
  const set = paired.headers.getSetCookie().map((line) => line.split(";")[0]);
  return { cookie: set.join("; "), token: body.token, id: body.session?.id ?? body.id, body };
}
