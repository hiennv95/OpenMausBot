import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdir, mkdtemp, writeFile } from "node:fs/promises";
import { get, request } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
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

const [{ credentialHash, keyId, psk }, { parseDescriptor }, { TRANSPORT_DIRECT }, { dial }] = await Promise.all([
  importUpstream("companion/src/e2e/credentials.ts"),
  importUpstream("companion/src/e2e/descriptor.ts"),
  importUpstream("companion/src/e2e/noise.ts"),
  importUpstream("companion/src/e2e/phone.ts"),
]);

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
export const SNAPSHOT = "/api/bots?messages=200&tail=20";
const run = promisify(execFile);
const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
export const JSON_HEADERS = { "content-type": "application/json" };

// T1 is pinned Node with its Companion, T2 is Rust behind Node's Companion, T3 is Rust with its own Companion.
export const TOPOLOGIES = ["T1", "T2", "T3"];

export async function call(server, method, path, body) {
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

// `legacy`: behind Node's Companion the first phone pairs over plain HTTP, as an app from before encryption did.
// The Rust Companion has no plain listener; its fixture devices written by Node's DeviceRegistry stand in (`seeded`).
export async function rig(t, topology, { reply, cadence, legacy = false }) {
  const side = topology === "T1" ? "node" : "rust";
  const root = await mkdtemp(join(tmpdir(), `omb-companion-${topology}-`));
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
  const { bot, active: thread, firstTask } = JSON.parse(stdout.trim().split("\n").at(-1));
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
  let seeded = null;
  if (side === "rust") {
    const { stdout: fleet } = await run(process.execPath, [
      upstreamPath("backend/rust/tests/fixtures/companion-direct.mjs"), "seed-local",
    ], { env: { HOME: root, OMB_COMPANION_DIR: companionDir }, timeout: 10_000 });
    seeded = JSON.parse(fleet);
  }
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
  let phone = null;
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
    phone = await pairReferencePhone(t, api.url, companionToken, { legacy });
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
  return { api, bot, thread, firstTask, desktop, devices, connect, revoke, wsBase, closers, phone, companionDir, seeded };
}

// The fixture's openEvents gives up after 5 s; a reply here streams for longer.
export async function openEvents(session, token, cursor) {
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

export function collect(response) {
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

// A request over one encrypted stream whose body is written by the caller, piece by piece.
export function openRequest(session, token, method, path, length) {
  const req = request({
    host: "companion", method, path,
    headers: { authorization: `Bearer ${token}`, ...JSON_HEADERS, "content-length": String(length) },
    createConnection: () => session.openStream(),
  });
  const result = new Promise((resolve) => {
    let answered = false;
    req.once("response", (response) => {
      answered = true;
      const chunks = [];
      response.on("data", (chunk) => chunks.push(chunk));
      response.once("end", () => resolve({ status: response.statusCode, body: Buffer.concat(chunks).toString("utf8") }));
      response.once("close", () => resolve({ status: response.statusCode, body: null, aborted: true }));
      response.once("error", () => {});
    });
    req.on("error", () => {});
    req.once("close", () => { if (!answered) resolve(null); });
  });
  return { req, result };
}

export const within = (promise, label, ms = 5_000) => Promise.race([
  promise, new Promise((_, reject) => setTimeout(() => reject(new Error(`${label} did not happen within ${ms / 1000} s`)), ms).unref()),
]);
export const isDelta = ({ frame }) => frame.kind === "runtime" && frame.event.type === "content.delta" && frame.event.streamKind === "assistant_text";
export const isCompleted = ({ frame }) => frame.kind === "runtime" && frame.event.type === "turn.completed";
export const deltaText = (seen) => seen.filter(isDelta).map(({ frame }) => frame.event.delta).join("");

export async function startTurn(r, session, token, text = "Stream to this phone.") {
  const sent = await http(session, "POST", `/api/bots/${r.bot}/messages`, {
    token, headers: JSON_HEADERS, body: JSON.stringify({ threadId: r.thread, text, sendId: randomUUID() }),
  });
  assert.equal(sent.status, 202, sent.body.toString());
}
