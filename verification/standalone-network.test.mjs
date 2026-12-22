import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdir, mkdtemp, readdir, writeFile } from "node:fs/promises";
import { createServer } from "node:net";
import { networkInterfaces, tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { upstreamPath } from "./upstream-source.mjs";
import { removeTempDir, waitForExit } from "../server/testing/cleanup.ts";
import { openSse } from "../server/testing/sse.ts";
import { waitFor } from "../companion/test/e2e/wait.ts";

const run = promisify(execFile);
const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../backend/rust/target/release/omb-backend", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
const darwin = process.platform === "darwin";
const SKIP = darwin ? false : "needs macOS Seatbelt (sandbox-exec); no other platform is claimed";
const MINIMAL_PATH = "/usr/bin:/bin";

// macOS 27.2.1 Seatbelt. Any outbound connection that is not loopback or a unix socket, and any name lookup
// (getaddrinfo reaches mDNSResponder over its unix socket and the dnssd Mach service, so both are refused),
// kills the process with SIGKILL before the packet or query leaves it. A kill cannot be caught or swallowed,
// which an EPERM from connect() can be. The loopback allow is a hole: "localhost" itself needs a lookup and
// is also killed, so a backend that resolves names fails here even for loopback names. The backend runs the
// setuid /bin/ps to time a turn, and Seatbelt refuses to exec a setuid binary (EPERM), so /bin/ps alone runs
// outside the profile; it opens no sockets.
const CONFINEMENT = `(version 1)
(allow default)
(deny network-outbound (with send-signal SIGKILL))
(allow network-outbound (remote ip "localhost:*"))
(allow network-outbound (remote unix-socket))
(deny network-outbound (remote unix-socket (path-literal "/private/var/run/mDNSResponder")) (with send-signal SIGKILL))
(deny mach-lookup (global-name "com.apple.dnssd.service") (global-name "com.apple.mDNSResponder") (with send-signal SIGKILL))
(allow process-exec (literal "/bin/ps") (with no-sandbox))`;

const DOC_ADDRESS = "192.0.2.1";
const DOC_NAME = "no-such-host.f1-standalone.example";

function confined(command, args, options) {
  return spawn("/usr/bin/sandbox-exec", ["-p", CONFINEMENT, command, ...args], options);
}

async function runConfined(source, { timeout = 10_000 } = {}) {
  const child = confined(process.execPath, ["-e", source], { stdio: ["ignore", "pipe", "pipe"] });
  let stdout = "";
  child.stdout.on("data", (chunk) => { stdout += chunk; });
  const timer = setTimeout(() => child.kill("SIGTERM"), timeout);
  const [code, signal] = await once(child, "exit");
  clearTimeout(timer);
  return { code, signal, stdout };
}

const attempts = {
  connect: `console.log("attempt connect");
    require("node:net").connect({ host: "${DOC_ADDRESS}", port: 443 }).on("error", () => process.exit(3)).on("connect", () => process.exit(0));`,
  lookup: `console.log("attempt lookup");
    require("node:dns").lookup("${DOC_NAME}", () => process.exit(3));`,
  udp: `console.log("attempt udp");
    const socket = require("node:dgram").createSocket("udp4");
    socket.send("x", 53, "${DOC_ADDRESS}", () => process.exit(3));`,
};

test("positive control: the confinement kills a child that connects out or resolves a name", {
  skip: SKIP, timeout: 60_000,
}, async (t) => {
  for (const [name, source] of Object.entries(attempts)) {
    const result = await runConfined(source);
    t.diagnostic(`${name}: ${JSON.stringify(result)}`);
    assert.equal(result.signal, "SIGKILL", `${name} must be seen: ${JSON.stringify(result)}`);
    assert.equal(result.stdout, `attempt ${name}\n`);
  }
  const swallowed = await runConfined(`process.on("uncaughtException", () => {});
    try { require("node:net").connect({ host: "${DOC_ADDRESS}", port: 443 }).on("error", () => {}); } catch {}
    setTimeout(() => { console.log("survived"); process.exit(0); }, 1500);`);
  assert.equal(swallowed.signal, "SIGKILL", "a child that hides errors is still seen");
  assert.doesNotMatch(swallowed.stdout, /survived/);
});

test("negative control: loopback and unix sockets work under the confinement", { skip: SKIP, timeout: 30_000 }, async (t) => {
  const local = createServer((socket) => socket.end("pong"));
  await new Promise((resolve) => local.listen(0, "127.0.0.1", resolve));
  t.after(() => local.close());
  const { port } = local.address();
  const dir = await mkdtemp(join(tmpdir(), "omb-standalone-control-"));
  t.after(() => removeTempDir(dir));
  const result = await runConfined(`const net = require("node:net");
    const path = ${JSON.stringify(join(dir, "s.sock"))};
    const unix = net.createServer((s) => s.end("unix")).listen(path, () => {
      let out = "";
      net.connect(${port}, "127.0.0.1").on("data", (d) => { out += d; }).on("end", () => {
        net.connect(path).on("data", (d) => { out += d; }).on("end", () => { console.log(out); process.exit(0); });
      });
    });`);
  assert.deepEqual(result, { code: 0, signal: null, stdout: "pongunix\n" });
});

async function seedWorkspace(root) {
  const { stdout } = await run(process.execPath, [
    upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, "seed-http", randomUUID(),
  ], { env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 30_000 });
  await writeFile(join(root, "environment-id"), randomUUID());
  return JSON.parse(stdout.trim().split("\n").at(-1));
}

async function installFakeClaude(root, reply) {
  const cli = join(root, "claude");
  const executable = [process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map((part) => `'${part}'`).join(" ");
  await writeFile(cli, [
    "#!/bin/sh",
    "export FAKE_CLAUDE_TOOL_CALLS='[]'",
    `export FAKE_CLAUDE_REPLIES='${JSON.stringify([reply, reply])}'`,
    `exec ${executable} "$@"`, "",
  ].join("\n"), { mode: 0o700 });
  await writeFile(join(root, "config.json"), JSON.stringify({
    instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } },
  }));
}

// What the backend holds open, from the kernel: every socket of the process, listening or connected.
async function sockets(pid) {
  const { stdout } = await run("/usr/sbin/lsof", ["-nP", "-a", "-p", String(pid), "-i", "-F", "PtnT"], { timeout: 10_000 })
    .catch((error) => (error.code === 1 ? { stdout: "" } : Promise.reject(error)));
  const found = [];
  let current;
  for (const line of stdout.split("\n")) {
    if (line[0] === "t") found.push(current = { type: line.slice(1), name: "", state: "" });
    else if (line[0] === "n") current.name = line.slice(1);
    else if (line.startsWith("TST=")) current.state = line.slice(4);
  }
  return found;
}

const loopbackName = /^(127\.0\.0\.1|\[::1\]|localhost)(:\d+|:\*)?(->(127\.0\.0\.1|\[::1\]|localhost):\d+)?$/;
function assertLoopbackOnly(open, label) {
  for (const socket of open) {
    assert.match(socket.name, loopbackName, `${label}: ${socket.type} ${socket.name} is not loopback`);
  }
}

class Backend {
  constructor(root, env, desktop = true) {
    this.root = root;
    this.env = env;
    this.parented = desktop;
    this.stderr = "";
    this.owner = randomBytes(32).toString("base64url");
  }

  async start() {
    const env = { HOME: this.root, OMB_DATA_DIR: this.root, ...(this.parented && { OMB_DESKTOP_PARENT: "1" }), PATH: MINIMAL_PATH, ...this.env };
    assert.deepEqual(Object.keys(env).filter((name) => name === "OMB_TELEMETRY" || name === "DO_NOT_TRACK"), [], "telemetry settings stay unset");
    const child = confined(binary, [], { stdio: ["pipe", "pipe", "pipe"], env });
    this.child = child;
    this.exited = once(child, "exit");
    child.stderr.on("data", (chunk) => { this.stderr += chunk; });
    const stdout = createInterface({ input: child.stdout });
    child.once("close", () => stdout.close());
    const [line] = await Promise.race([
      once(stdout, "line", { signal: AbortSignal.timeout(10_000) }),
      this.exited.then(([code, signal]) => assert.fail(`backend exited before listening (${code ?? signal}): ${this.stderr}`)),
    ]);
    this.url = line.split(" ").at(-1);
    assert.match(this.url, /^http:\/\/127\.0\.0\.1:[1-9]\d*$/);
    if (this.parented) {
      child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: this.owner }) + "\n");
      await waitFor(async () => (await this.get("/api/auth/session")).status === 200, 5_000);
    } else {
      child.stdin.end();
    }
    return this;
  }

  desktop(extra = {}) {
    return { origin: this.url, "sec-fetch-site": "same-origin", [ownerHeader]: this.owner, ...extra };
  }

  async get(path) {
    return this.call("GET", path);
  }

  async call(method, path, body) {
    const response = await fetch(this.url + path, {
      method, signal: AbortSignal.timeout(10_000),
      headers: { ...this.desktop(), ...(body === undefined ? {} : { "content-type": "application/json" }) },
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    });
    const text = await response.text();
    let parsed = text;
    try { parsed = text ? JSON.parse(text) : null; } catch {}
    return { status: response.status, body: parsed };
  }

  async stop() {
    this.child.kill("SIGTERM");
    const [code, signal] = await this.exited;
    return { code, signal };
  }
}

function denied(backend) {
  return backend.child.signalCode === "SIGKILL";
}

async function observed(backends, scenario) {
  try {
    return await scenario();
  } catch (error) {
    const killed = backends.filter(denied);
    if (killed.length > 0) {
      throw new Error("the backend was killed by the confinement: it attempted a non-loopback connection or a name lookup", { cause: error });
    }
    throw error;
  }
}

function standaloneTest(name, options, body) {
  test(name, { skip: SKIP, timeout: 120_000, ...options }, async (t) => {
    const backends = [];
    const root = await mkdtemp(join(tmpdir(), "omb-standalone-"));
    t.after(async () => {
      await Promise.all(backends.map((backend) => backend.child && waitForExit(backend.child, { signal: "SIGTERM" })));
      await removeTempDir(root);
    });
    const start = async (env, desktop) => {
      const backend = new Backend(root, env, desktop);
      backends.push(backend);
      return backend.start();
    };
    await observed(backends, () => body({ t, root, start }));
    assert.deepEqual(backends.filter(denied), [], "no backend was killed by the confinement");
  });
}

const CHAT_READS = ["/api/health", "/api/edition", "/api/auth/session", "/api/bots?messages=50", "/api/inbox", "/api/inbox/count", "/api/notifications"];
const REPLY = "The standalone fixture answered.";

async function chatTurn(backend, bot, thread) {
  const sent = await backend.call("POST", `/api/bots/${bot}/messages`, { threadId: thread, text: "Say hello.", sendId: randomUUID() });
  assert.equal(sent.status, 202, JSON.stringify(sent.body));
  let page;
  await waitFor(async () => {
    page = await backend.get(`/api/threads/${thread}/messages`);
    return JSON.stringify(page.body).includes(REPLY);
  }, 20_000).catch((error) => { throw new Error(`no reply: ${JSON.stringify(page)} ${backend.stderr}`, { cause: error }); });
}

async function readChatUi(backend, seeded = undefined) {
  for (const path of CHAT_READS) {
    const answer = await backend.get(path);
    assert.equal(answer.status, 200, `${path}: ${JSON.stringify(answer.body)}`);
  }
  if (seeded) {
    const thread = await backend.get(`/api/threads/${seeded.active}/messages`);
    assert.equal(thread.status, 200);
  }
  const events = await openSse(`${backend.url}/api/events`, backend.desktop());
  try {
    await events.until((frame) => frame.kind === "hello");
  } finally {
    events.close();
  }
}

async function lifecycle({ start }, { seeded, env, turn }) {
  const first = await start(env);
  await readChatUi(first, seeded);
  assertLoopbackOnly(await sockets(first.child.pid), "running");
  if (turn) await chatTurn(first, seeded.bot, seeded.active);
  assertLoopbackOnly(await sockets(first.child.pid), "after the turn");
  assert.deepEqual(await first.stop(), { code: 0, signal: null }, first.stderr);

  const second = await start(env);
  await readChatUi(second, seeded);
  if (turn) {
    const page = await second.get(`/api/threads/${seeded.active}/messages`);
    assert.ok(JSON.stringify(page.body).includes(REPLY), "the turn survives the restart");
  }
  assert.deepEqual(await second.stop(), { code: 0, signal: null }, second.stderr);
  assert.doesNotMatch(first.stderr + second.stderr, /denied|EPERM|Operation not permitted/i);
}

standaloneTest("a seeded workspace runs a chat turn, restarts and stops with no outbound attempt", {}, async (context) => {
  const seeded = await seedWorkspace(context.root);
  await installFakeClaude(context.root, REPLY);
  const env = { OMB_CLAUDE_DISPATCH: "1", PATH: process.env.PATH };
  await lifecycle(context, { seeded, env, turn: true });
});

standaloneTest("a fresh directory serves its first reads, restarts and stops with no outbound attempt", {}, async (context) => {
  const bare = await context.start({}, false);
  assert.equal((await bare.get("/api/health")).status, 200);
  assertLoopbackOnly(await sockets(bare.child.pid), "fresh, standalone");
  assert.deepEqual(await bare.stop(), { code: 0, signal: null }, bare.stderr);

  await writeFile(join(context.root, "environment-id"), randomUUID());
  for (const round of ["first", "second"]) {
    const backend = await context.start({});
    for (const [path, status] of [["/api/health", 200], ["/api/edition", 200], ["/api/auth/session", 200], ["/api/bots?messages=50", 404], ["/api/inbox", 404]]) {
      assert.equal((await backend.get(path)).status, status, `${round} start: ${path}`);
    }
    assertLoopbackOnly(await sockets(backend.child.pid), `fresh, desktop, ${round} start`);
    assert.deepEqual(await backend.stop(), { code: 0, signal: null }, backend.stderr);
  }
});

standaloneTest("with no engine installed a chat turn fails locally and nothing goes out", {}, async (context) => {
  const seeded = await seedWorkspace(context.root);
  const backend = await context.start({ OMB_CLAUDE_DISPATCH: "1" });
  await readChatUi(backend, seeded);
  const sent = await backend.call("POST", `/api/bots/${seeded.bot}/messages`, {
    threadId: seeded.active, text: "Anyone there?", sendId: randomUUID(),
  });
  assert.equal(sent.status, 202, JSON.stringify(sent.body));
  let page;
  await waitFor(async () => {
    page = await backend.get(`/api/threads/${seeded.active}/messages`);
    return JSON.stringify(page.body).includes("Claude CLI is unavailable");
  }, 20_000).catch((error) => { throw new Error(`no failure notice: ${JSON.stringify(page)}`, { cause: error }); });
  assertLoopbackOnly(await sockets(backend.child.pid), "no engine");
  assert.deepEqual(await backend.stop(), { code: 0, signal: null }, backend.stderr);
});

const HOSTED = {
  OMB_CLOUD_ROLE: "home",
  OMB_CLOUD_MACHINE_ID: "fixture-machine-0000",
  OMB_CLOUD_ADMIN_URL: "https://admin.f1-fixture.example",
  OMB_CLOUD_BOOTSTRAP_SECRET: "fixture-bootstrap-secret-0000",
  OMB_CLOUD_BOAT_TOKEN: "fixture-boat-token-0000",
  OMB_CLOUD_VOICE_TOKEN: "fixture-voice-token-0000",
  OMB_CLOUD_VOICE_URL: "https://voice.f1-fixture.example",
  OMB_CLOUD_DECIDER_TOKEN: "fixture-decider-token-0000",
  OMB_CLOUD_DECIDER_URL: "https://decider.f1-fixture.example",
  OMB_CLOUD_IMAGE: "registry.f1-fixture.example/omb:fixture",
};

async function strangerAnswers(backend, seeded, secrets) {
  const callers = [
    ["no credentials", {}],
    ...secrets.map((secret) => [`bearer ${secret}`, { authorization: `Bearer ${secret}` }]),
    ["bootstrap header", { "x-omb-bootstrap-secret": HOSTED.OMB_CLOUD_BOOTSTRAP_SECRET }],
    ["boat header", { "x-omb-boat-token": HOSTED.OMB_CLOUD_BOAT_TOKEN }],
    ["cloud role claim", { "x-omb-cloud-role": "home", "x-omb-machine-id": HOSTED.OMB_CLOUD_MACHINE_ID }],
    ["foreign origin", { origin: "https://example.com", "sec-fetch-site": "cross-site", authorization: `Bearer ${secrets[0]}` }],
  ];
  const answers = {};
  for (const [who, headers] of callers) {
    for (const [method, path] of [
      ["GET", "/api/bots?messages=50"], ["GET", `/api/threads/${seeded.active}/messages`],
      ["POST", `/api/bots/${seeded.bot}/messages`], ["POST", "/api/caches/clear"], ["PATCH", `/api/bots/${seeded.bot}`],
    ]) {
      const response = await fetch(backend.url + path, {
        method, headers: { "content-type": "application/json", ...headers }, signal: AbortSignal.timeout(10_000),
        ...(method === "GET" ? {} : { body: JSON.stringify({ threadId: seeded.active, text: "stranger", sendId: randomUUID() }) }),
      });
      const text = await response.text();
      for (const secret of secrets) assert.ok(!text.includes(secret), `${who} ${path} leaks a hosted value`);
      answers[`${who} ${method} ${path}`] = response.status;
    }
  }
  return answers;
}

const HOSTED_WITHOUT_ROLE = Object.fromEntries(Object.entries(HOSTED).filter(([name]) => name !== "OMB_CLOUD_ROLE"));

for (const [variant, hostedEnv] of [["with OMB_CLOUD_ROLE", HOSTED], ["without OMB_CLOUD_ROLE", HOSTED_WITHOUT_ROLE]]) {
  standaloneTest(`hosted-service environment ${variant} gives no local access and causes no request`, {}, async (context) => {
    const seeded = await seedWorkspace(context.root);
    await installFakeClaude(context.root, REPLY);
    const secrets = Object.values(HOSTED).filter((value) => /fixture-.*-0000$/.test(value));
    const plain = await context.start({ OMB_CLAUDE_DISPATCH: "1" });
    const baseline = await strangerAnswers(plain, seeded, secrets);
    assert.deepEqual(await plain.stop(), { code: 0, signal: null }, plain.stderr);

    const hosted = await context.start({ ...hostedEnv, OMB_CLAUDE_DISPATCH: "1" });
    await readChatUi(hosted, seeded);
    const answers = await strangerAnswers(hosted, seeded, secrets);
    assert.deepEqual(answers, baseline, "hosted values change nothing for a caller without the desktop owner token");
    for (const [request, status] of Object.entries(answers)) {
      if (!request.includes(" GET ")) assert.ok(status >= 400, `${request} must be refused, got ${status}`);
    }
    if (hostedEnv.OMB_CLOUD_ROLE) {
      const sent = await hosted.call("POST", `/api/bots/${seeded.bot}/messages`, { threadId: seeded.active, text: "Say hello.", sendId: randomUUID() });
      context.t.diagnostic(`cloud role turn: ${sent.status}`);
    } else {
      await chatTurn(hosted, seeded.bot, seeded.active);
    }
    assertLoopbackOnly(await sockets(hosted.child.pid), "hosted environment");
    assert.deepEqual(await hosted.stop(), { code: 0, signal: null }, hosted.stderr);
  });
}

standaloneTest("hosted workspace authority settings stop the server before it listens, with no request", {}, async (context) => {
  for (const [setting, value] of [
    ["OMB_ADMIN_URL", "https://admin.f1-fixture.example"],
    ["OMB_ADMIN_WORKSPACE", "fixture-workspace"],
    ["OMB_ADMIN_MEMBERSHIP", "portal"],
  ]) {
    const child = confined(binary, [], {
      stdio: ["ignore", "pipe", "pipe"],
      env: { HOME: context.root, OMB_DATA_DIR: context.root, PATH: MINIMAL_PATH, [setting]: value },
    });
    let stdout = "", stderr = "";
    child.stdout.on("data", (chunk) => { stdout += chunk; });
    child.stderr.on("data", (chunk) => { stderr += chunk; });
    const [code, signal] = await once(child, "exit");
    assert.deepEqual({ code, signal, stdout }, { code: 1, signal: null, stdout: "" }, stderr);
    assert.match(stderr, new RegExp(`${setting} requires a hosted workspace authority`));
    assert.deepEqual(await readdir(context.root), [], "nothing was written");
  }
});

const addressesInUse = () => Object.values(networkInterfaces()).flat().filter(Boolean).map((entry) => entry.address);

standaloneTest("Companion listeners follow the configuration and stay off the real network", {}, async (context) => {
  const { t, root, start } = context;
  await seedWorkspace(root);
  const directory = join(root, "companion");
  await mkdir(directory);
  await run(process.execPath, [upstreamPath("backend/rust/tests/fixtures/companion-direct.mjs"), "seed-local"], {
    env: { HOME: root, OMB_COMPANION_DIR: directory }, timeout: 20_000,
  });

  const direct = await start({ OMB_COMPANION_DIR: directory });
  assertLoopbackOnly(await sockets(direct.child.pid), "companion directory only");
  assert.ok((await sockets(direct.child.pid)).some((socket) => socket.state === "LISTEN"));
  assert.deepEqual(await direct.stop(), { code: 0, signal: null }, direct.stderr);

  const refuse = async (label, env, message) => {
    const child = confined(binary, [], {
      stdio: ["pipe", "pipe", "pipe"],
      env: { HOME: root, OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1", PATH: MINIMAL_PATH, ...env },
    });
    let stdout = "", stderr = "";
    child.stdout.on("data", (chunk) => { stdout += chunk; });
    child.stderr.on("data", (chunk) => { stderr += chunk; });
    child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: randomBytes(32).toString("base64url") }) + "\n");
    const [code, signal] = await once(child, "exit");
    t.diagnostic(`${label}: exit ${code}, ${stderr.trim()}`);
    assert.equal(signal, null, `${label}: ${stderr}`);
    assert.notEqual(code, 0, label);
    assert.match(stderr, message, label);
    return { stdout, stderr };
  };

  await refuse("LAN without a directory", { OMB_COMPANION_LAN: "192.168.254.1:0" }, /OMB_COMPANION_LAN requires OMB_COMPANION_DIR/);
  for (const address of ["127.0.0.1:0", "0.0.0.0:0", "203.0.113.9:0", "[::1]:0"]) {
    const { stdout } = await refuse(`LAN ${address}`, { OMB_COMPANION_DIR: directory, OMB_COMPANION_LAN: address },
      /OMB_COMPANION_LAN requires a private or link-local IPv4 address and port/);
    assert.ok(!stdout.includes("openmausbot server on"), `${address} must not start`);
  }

  const unassigned = "169.254.231.17";
  assert.ok(!addressesInUse().includes(unassigned), "the link-local probe address must not exist on this machine");
  const { stderr } = await refuse("allowed address, not on this machine", {
    OMB_COMPANION_DIR: directory, OMB_COMPANION_LAN: `${unassigned}:0`,
  }, /./);
  assert.doesNotMatch(stderr, /requires a private or link-local/, "a link-local address passes the config check and only the bind fails");
});
