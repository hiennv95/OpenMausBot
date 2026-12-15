import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { randomBytes } from "node:crypto";
import { mkdtemp } from "node:fs/promises";
import { get } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { http, json, waitFor } from "../../companion/test/e2e/rig.ts";
import { removeTempDir, waitForExit } from "../../server/testing/cleanup.ts";
import { freePortBlock } from "../../server/testing/ports.ts";

import { importUpstream, upstreamPath } from "../upstream-source.mjs";
const egressGuard = fileURLToPath(new URL("../../scripts/testing/bench-launch-block.cjs", import.meta.url));
const snapshotPath = "/api/bots?messages=200&tail=20";
const loopbackListener = `data:text/javascript,${encodeURIComponent(`
  import { writeSync } from "node:fs";
  import { syncBuiltinESMExports } from "node:module";
  import { Server } from "node:net";
  import os from "node:os";
  os.networkInterfaces = () => ({
    fixture: [{ address: "127.0.0.1", internal: false, family: "IPv4",
      netmask: "255.0.0.0", cidr: "127.0.0.1/8", mac: "00:00:00:00:00:00" }]
  });
  syncBuiltinESMExports();
  const devicePort = Number(process.env.OMB_COMPANION_PORT);
  const pending = new Set([devicePort, Number(process.env.OMB_CONTROL_PORT)]);
  const listen = Server.prototype.listen;
  Server.prototype.listen = function (port, host, ...rest) {
    if (port === devicePort && host === "0.0.0.0") host = "127.0.0.1";
    if (host === "127.0.0.1" && pending.has(port)) {
      const failed = (error) => {
        if (error.code === "EADDRINUSE") writeSync(1, "fixture companion port busy\\n");
      };
      this.once("error", failed);
      this.once("listening", () => {
        this.removeListener("error", failed);
        pending.delete(port);
        if (!pending.size) writeSync(1, "fixture companion bound\\n");
      });
    }
    return listen.call(this, port, host, ...rest);
  };
`)}`;

const [
  { credentialHash, keyId, psk },
  { parseDescriptor },
  { generateKeyPair, TRANSPORT_DIRECT },
  { dial },
] = await Promise.all([
  importUpstream("companion/src/e2e/credentials.ts"),
  importUpstream("companion/src/e2e/descriptor.ts"),
  importUpstream("companion/src/e2e/noise.ts"),
  importUpstream("companion/src/e2e/phone.ts"),
]);

const parentPort = `data:text/javascript,${encodeURIComponent(`
  import { readFileSync } from "node:fs";
  const frames = JSON.parse(readFileSync(0, "utf8"));
  Object.defineProperty(process, "parentPort", {
    value: {
      on(event, listener) {
        if (event === "message") setImmediate(() => frames.forEach((data) => listener({ data })));
      },
      postMessage() {},
    },
  });
`)}`;
export const REFERENCE_PHONE_APP = "test/1";

async function waitForListeners(child, signal) {
  const waiting = new AbortController();
  const listening = AbortSignal.any([waiting.signal, AbortSignal.timeout(5_000), ...(signal ? [signal] : [])]);
  const lines = createInterface({ input: child.stdout, signal: listening });
  const announcement = async () => {
    for await (const line of lines) {
      if (line === "fixture companion bound") return true;
      if (line === "fixture companion port busy") return false;
    }
    listening.throwIfAborted();
    throw new Error("Companion exited before binding its fixture ports");
  };
  try {
    return await Promise.race([
      announcement(),
      once(child, "error", { signal: listening }).then(([error]) => { throw error; }),
    ]);
  } finally {
    waiting.abort();
    lines.close();
    child.stdout.resume();
  }
}

export async function pairReferencePhone(t, upstreamUrl, companionToken, {
  deviceCount = 1, legacy = false, findPort = () => freePortBlock([0, 1]),
} = {}) {
  const directory = await mkdtemp(join(tmpdir(), "omb-mobile-direct-"));
  let child;
  const sessions = new Set();
  t.after(async () => {
    for (const session of sessions) session.shutdown();
    await waitForExit(child, { signal: "SIGTERM" });
    await removeTempDir(directory);
  });
  let port;
  const plain = () => `http://127.0.0.1:${port}`;
  const upstreamPort = Number(new URL(upstreamUrl).port);
  const controlToken = randomBytes(32).toString("base64url");
  const control = (path, method = "GET", body) => fetch(`http://127.0.0.1:${port + 1}${path}`, {
    method,
    headers: {
      "x-openmausbot-control-token": controlToken,
      ...(body && { "content-type": "application/json" }),
    },
    ...(body ? { body: JSON.stringify(body) } : {}),
    signal: AbortSignal.timeout(1_000),
  });

  const transportKey = companionToken ? generateKeyPair().privateKey.toString("base64url") : null;
  const launch = () => {
    const desktop = transportKey ? ["--import", parentPort] : [];
    child = spawn(process.execPath, ["--require", egressGuard, "--import", loopbackListener, ...desktop, upstreamPath("companion/src/index.ts")], {
      env: {
        HOME: directory,
        USERPROFILE: directory,
        PATH: "",
        OMB_PORT: String(upstreamPort),
        OMB_COMPANION_DIR: directory,
        OMB_COMPANION_PORT: String(port),
        OMB_CONTROL_PORT: String(port + 1),
        OMB_CONTROL_TOKEN: controlToken,
        OMB_COMPANION_NAME: "Direct fixture",
        OMB_APP_VERSION: "1.2.3-rc.1+fixture",
        OMB_COMPANION_E2E: "1",
        OMB_COMPANION_BONJOUR: "0",
      },
      stdio: [transportKey ? "pipe" : "ignore", "pipe", "inherit"],
    });
    if (transportKey) child.stdin.end(JSON.stringify([
      { type: "openmausbot:companion-mutation-token", token: companionToken, controlToken },
      { type: "openmausbot:companion-e2e", transportKey, relay: null },
    ]));
  };
  const startCompanion = async () => {
    for (let attempt = 0; attempt < 3; attempt++) {
      port ??= await findPort();
      launch();
      if (await waitForListeners(child, t.signal)) {
        await waitForReadiness();
        return;
      }
      await waitForExit(child, { signal: "SIGTERM" });
      port = undefined;
    }
    throw new Error("Companion fixture could not bind after three port collisions");
  };
  const waitForReadiness = () => waitFor(async () => {
    assert.equal(child.exitCode ?? child.signalCode, null, "Companion exited before readiness");
    const response = await control("/state").catch(() => null);
    if (!response) return false;
    assert.equal(response.status, 200);
    const current = await response.json();
    assert.equal(current.e2e.relay, "off");
    if (!current.e2e.enabled) return false;
    const health = await fetch(plain() + "/api/health", { signal: AbortSignal.timeout(1_000) }).catch(() => null);
    if (!health) return false;
    return health.ok && (await health.json()).app === "openmausbot";
  });
  await startCompanion();
  const unpaired = await fetch(plain() + snapshotPath, { signal: t.signal });
  assert.equal(unpaired.status, 401);
  await unpaired.arrayBuffer();

  const invite = async () => {
    const invitation = await control("/pairing", "POST");
    assert.equal(invitation.status, 201);
    return invitation.json();
  };
  const state = await invite();
  const descriptor = parseDescriptor(state.e2e.descriptor);
  assert.equal(descriptor.outcome, "ok");
  assert.equal(descriptor.hostId, null);
  const key = descriptor.transportKey;
  const connect = async (token) => {
    const session = await dial({
      url: `ws://127.0.0.1:${port}/v1/e2e`, transportByte: TRANSPORT_DIRECT,
      remoteStatic: key, psk: psk(credentialHash(token), keyId(key)), app: REFERENCE_PHONE_APP,
    });
    sessions.add(session);
    void session.closed.then(() => sessions.delete(session));
    return session;
  };

  const redeem = async (credential, deviceName) => {
    const pairing = await connect(credential);
    try {
      assert.equal((await http(pairing, "GET", snapshotPath)).status, 401);
      const paired = await http(pairing, "POST", "/api/pair", {
        body: JSON.stringify({ credential, deviceName }),
        headers: { "content-type": "application/json" },
      });
      assert.equal(paired.status, 201);
      return json(paired);
    } finally {
      pairing.shutdown();
    }
  };
  const registerLegacy = async () => {
    const response = await fetch(plain() + "/api/pair", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ credential: state.token, deviceName: "Reference phone" }),
      signal: AbortSignal.timeout(2_000),
    });
    assert.equal(response.status, 201);
    return response.json();
  };
  const { token, device } = await (legacy ? registerLegacy() : redeem(state.token, "Reference phone"));
  for (let index = 1; index < deviceCount; index++) {
    const additional = await invite();
    const paired = await redeem(additional.token, "Other phone");
    const confirmed = await connect(paired.token);
    try {
      assert.equal((await http(confirmed, "GET", snapshotPath, { token: paired.token })).status, 200);
    } finally {
      confirmed.shutdown();
    }
  }
  return {
    token, device, control, connect,
    get plain() { return plain(); },
    get pid() { return child.pid; },
    async restart() {
      await waitForExit(child, { signal: "SIGTERM" });
      await startCompanion();
    },
  };

}

export async function openEvents(session, token, cursor) {
  const req = get({
    host: "companion",
    path: "/api/events?frames=thread",
    headers: { authorization: `Bearer ${token}`, "last-event-id": cursor },
    createConnection: () => session.openStream(),
    signal: AbortSignal.timeout(5_000),
  });
  try {
    const [response] = await once(req, "response");
    assert.equal(response.statusCode, 200);
    assert.match(response.headers["content-type"], /^text\/event-stream/);
    return { req, response };
  } catch (error) {
    req.destroy();
    throw error;
  }
}

export async function replay(session, token, cursor, complete) {
  const { req, response } = await openEvents(session, token, cursor);
  try {
    const frames = [];
    response.setEncoding("utf8");
    let buffer = "";
    for await (const chunk of response) {
      buffer += chunk;
      let end;
      while ((end = buffer.indexOf("\n\n")) >= 0) {
        const fields = buffer.slice(0, end).split("\n");
        buffer = buffer.slice(end + 2);
        const data = fields.find((line) => line.startsWith("data: "));
        if (!data) continue;
        const frame = JSON.parse(data.slice(6));
        if (frame.seq !== undefined) {
          const epoch = frames[0].cursor.split(":")[0];
          assert.ok(fields.includes(`id: ${epoch}:${frame.seq}`));
        }
        frames.push(frame);
        if (complete(frame)) return frames;
      }
    }
    assert.fail("Companion closed the stream before the expected message");
  } finally {
    req.destroy();
  }
}
