import assert from "node:assert/strict";
import { EventEmitter, once } from "node:events";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { PassThrough } from "node:stream";
import test from "node:test";
import { createLoginHandoffClient } from "./cloud-logins.mjs";
import { createManagedDesktopRelay } from "./managed-desktop.mjs";
import { RUST_BACKEND_UNAVAILABLE, RUST_BRIDGE_UNSUPPORTED, RUST_MISSING_BRIDGES, desktopServerBackend, executableTarget, ensureEnvironmentId, rustServerBinary, spawnRustServer, startServerChild } from "./rust-server-child.mjs";

test("the Node server is the default and only OMB_DESKTOP_BACKEND=rust starts omb-backend", () => {
  assert.equal(desktopServerBackend({}), "node");
  assert.equal(desktopServerBackend({ OMB_DESKTOP_BACKEND: "node" }), "node");
  assert.equal(desktopServerBackend({ OMB_DESKTOP_BACKEND: "Rust" }), "node");
  assert.equal(desktopServerBackend({ OMB_DESKTOP_BACKEND: "rust" }), "rust");
});

test("the binary comes from OMB_RUST_BIN, else the bundled resource, else nothing", () => {
  assert.equal(rustServerBinary({ resourcesPath: "/r", env: { OMB_RUST_BIN: "/x/omb-backend" }, exists: () => false }), "/x/omb-backend");
  assert.equal(rustServerBinary({ resourcesPath: "/r", env: {}, exists: (p) => p === path.join("/r", "omb-backend") }), path.join("/r", "omb-backend"));
  assert.equal(rustServerBinary({ resourcesPath: "/r", env: {}, exists: () => false }), null);
  assert.equal(rustServerBinary({ resourcesPath: "/r", env: {}, platform: "win32", exists: (p) => p === path.join("/r", "omb-backend.exe") }), path.join("/r", "omb-backend.exe"));
  assert.equal(rustServerBinary({ resourcesPath: "/r", env: {}, platform: "win32", exists: (p) => p === path.join("/r", "omb-backend") }), null);
});

test("a bundled binary does not start unless the Rust backend is asked for", () => {
  const base = { resourcesPath: "/r", env: {}, dataDir: "/d", log: () => {}, forkNode: () => "node-child", binaryFor: () => "/r/omb-backend", spawnRust: () => assert.fail("Rust started by default") };
  const saved = process.env.OMB_DESKTOP_BACKEND;
  delete process.env.OMB_DESKTOP_BACKEND;
  try {
    assert.equal(startServerChild(base), "node-child");
  } finally {
    if (saved !== undefined) process.env.OMB_DESKTOP_BACKEND = saved;
  }
});

test("a fresh data directory gets an environment identity the Rust binary accepts", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "omb-rust-child-"));
  const data = path.join(dir, "data");
  ensureEnvironmentId(data);
  const id = fs.readFileSync(path.join(data, "environment-id"), "utf8").trim();
  assert.match(id, /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
  ensureEnvironmentId(data);
  assert.equal(fs.readFileSync(path.join(data, "environment-id"), "utf8").trim(), id);
  fs.rmSync(dir, { recursive: true, force: true });
});

test("the owner token goes to stdin as one JSON line and other host messages throw", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "omb-rust-child-"));
  const written = [];
  const logs = [];
  const fake = new EventEmitter();
  fake.stdin = new PassThrough();
  fake.stdin.on("data", (chunk) => written.push(String(chunk)));
  const spawn = (binary, args, options) => {
    assert.equal(binary, "/bin/omb-backend");
    assert.deepEqual(args, []);
    assert.deepEqual(options.stdio, ["pipe", "pipe", "pipe"]);
    return fake;
  };
  const child = spawnRustServer({ binary: "/bin/omb-backend", env: {}, dataDir: dir, spawn, log: (m) => logs.push(m) });
  assert.equal(child, fake);
  child.postMessage({ type: "openmausbot:desktop-mutation-token", token: "abc", companionToken: null });
  assert.throws(() => child.postMessage({ type: "openmausbot:phone-secret-key", key: "k" }), { code: RUST_BRIDGE_UNSUPPORTED });
  assert.equal(written.length, 1);
  assert.deepEqual(JSON.parse(written[0]), { type: "openmausbot:desktop-mutation-token", token: "abc", companionToken: null });
  assert.match(written[0], /\n$/);
  assert.equal(logs.length, 1);
  assert.match(logs[0], /phone credential entry/);
  fs.rmSync(dir, { recursive: true, force: true });
});

const header = {
  "darwin-arm64": () => { const b = Buffer.alloc(32); b.writeUInt32LE(0xfeedfacf, 0); b.writeUInt32LE(0x0100000c, 4); return b; },
  "darwin-x64": () => { const b = Buffer.alloc(32); b.writeUInt32LE(0xfeedfacf, 0); b.writeUInt32LE(0x01000007, 4); return b; },
  "linux-x64": () => { const b = Buffer.alloc(64); b.set([0x7f, 0x45, 0x4c, 0x46, 2, 1]); b.writeUInt16LE(62, 18); return b; },
  "linux-arm64": () => { const b = Buffer.alloc(64); b.set([0x7f, 0x45, 0x4c, 0x46, 2, 1]); b.writeUInt16LE(183, 18); return b; },
  "win32-x64": () => { const b = Buffer.alloc(0x100); b.set([0x4d, 0x5a]); b.writeUInt32LE(0x80, 0x3c); b.set([0x50, 0x45, 0, 0], 0x80); b.writeUInt16LE(0x8664, 0x84); return b; },
};

test("a binary's target is read from its Mach-O, ELF or PE header", () => {
  for (const [target, bytes] of Object.entries(header)) assert.equal(executableTarget(bytes()), target);
  assert.equal(executableTarget(Buffer.from("#!/bin/sh\n")), null);
  assert.equal(executableTarget(Buffer.alloc(0)), null);
});

function rustStart({ binary, bytes, platform = "darwin", arch = "arm64" }) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "omb-rust-start-"));
  const file = binary ?? path.join(dir, "omb-backend");
  if (bytes) fs.writeFileSync(file, bytes);
  const logs = [];
  const spawned = [];
  const child = startServerChild({
    resourcesPath: dir, env: {}, dataDir: dir, log: (m) => logs.push(m), backend: "rust", platform, arch,
    binaryFor: () => file, forkNode: () => assert.fail("fell back to Node"), spawnRust: (options) => { spawned.push(options.binary); return "rust-child"; },
  });
  fs.rmSync(dir, { recursive: true, force: true });
  return { child, logs, spawned, file };
}

test("the chosen Rust backend starts when the binary matches this machine", () => {
  const { child, spawned, file } = rustStart({ bytes: header["darwin-arm64"]() });
  assert.equal(child, "rust-child");
  assert.deepEqual(spawned, [file]);
});

for (const [name, options, reason] of [
  ["is missing", { bytes: null }, /omb-backend was not found/],
  ["is built for another architecture", { bytes: header["darwin-x64"]() }, /built for darwin-x64, this machine is darwin-arm64/],
  ["is not an executable this platform runs", { bytes: Buffer.from("not a binary") }, /not a darwin-arm64 executable/],
]) {
  test(`with OMB_DESKTOP_BACKEND=rust a binary that ${name} fails with an explicit error and Node is not started`, async () => {
    const { child, logs, spawned } = rustStart(options);
    assert.deepEqual(spawned, []);
    const [code] = await once(child, "exit");
    assert.equal(code, 1);
    assert.equal(child.pid, undefined);
    assert.equal(child.rustBackendUnavailable, true);
    assert.doesNotThrow(() => child.kill());
    assert.throws(() => child.postMessage({ type: "openmausbot:desktop-mutation-token" }), { code: RUST_BACKEND_UNAVAILABLE });
    assert.equal(logs.length, 1);
    assert.match(logs[0], reason);
    assert.match(logs[0], /OMB_DESKTOP_BACKEND=rust/);
    assert.match(logs[0], /Node server was not started/);
  });
}

test("no bundled binary is looked up when the Node server is the backend", () => {
  const base = { resourcesPath: "/r", env: {}, dataDir: "/d", log: () => assert.fail("logged"), forkNode: () => "node-child" };
  assert.equal(startServerChild({ ...base, backend: "node", binaryFor: () => assert.fail("not consulted") }), "node-child");
});

test("a binary that cannot start is logged and reported as an exit, not thrown", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "omb-rust-child-"));
  const fake = new EventEmitter();
  fake.stdin = new PassThrough();
  const logs = [];
  const exits = [];
  const child = spawnRustServer({ binary: "/missing/omb-backend", env: {}, dataDir: dir, spawn: () => fake, log: (m) => logs.push(m) });
  child.on("exit", (code) => exits.push(code));
  assert.doesNotThrow(() => child.emit("error", Object.assign(new Error("spawn /missing/omb-backend ENOENT"), { code: "ENOENT" })));
  assert.equal(exits.length, 1);
  assert.notEqual(exits[0], 0);
  assert.match(logs.join("\n"), /ENOENT/);
  fs.rmSync(dir, { recursive: true, force: true });
});

function rustChild() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "omb-rust-child-"));
  const fake = new EventEmitter();
  fake.stdin = new PassThrough();
  let stdio;
  const child = spawnRustServer({ binary: "/bin/omb-backend", env: {}, dataDir: dir, spawn: (_binary, _args, options) => { stdio = options.stdio; return fake; } });
  fs.rmSync(dir, { recursive: true, force: true });
  return { child, stdio };
}

test("the grant of link commands reaches omb-backend as one line, as the desktop built it", () => {
  const written = [];
  const fake = new EventEmitter();
  fake.stdin = new PassThrough();
  fake.stdin.on("data", (chunk) => written.push(chunk.toString()));
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "omb-rust-child-"));
  const child = spawnRustServer({ binary: "/bin/omb-backend", env: {}, dataDir: dir, spawn: () => fake });
  const fact = { type: "openmausbot:link-commands", on: false, places: { cloud: false, s0a1b2c3d: true } };
  child.postMessage(fact);
  assert.deepEqual(written, [`${JSON.stringify(fact)}\n`]);
  fs.rmSync(dir, { recursive: true, force: true });
});

for (const [feature, types] of Object.entries(RUST_MISSING_BRIDGES)) {
  test(`rust bridge missing: ${feature}`, () => {
    const { child } = rustChild();
    for (const type of types) {
      assert.throws(() => child.postMessage({ type }), { code: RUST_BRIDGE_UNSUPPORTED, message: `Feature not yet on the Rust backend: ${feature}.` });
    }
  });
}

test("rust bridge missing: server-initiated host requests have no channel", () => {
  assert.ok(!rustChild().stdio.includes("ipc"));
});

test("the request relays keep the explicit Rust error", async () => {
  const { child } = rustChild();
  await assert.rejects(createManagedDesktopRelay().send(child, {}), { code: RUST_BRIDGE_UNSUPPORTED });
  await assert.rejects(createLoginHandoffClient().request(child, {}), { code: RUST_BRIDGE_UNSUPPORTED });
});
