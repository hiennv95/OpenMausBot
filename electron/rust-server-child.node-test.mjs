import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { PassThrough } from "node:stream";
import test from "node:test";
import { createLoginHandoffClient } from "./cloud-logins.mjs";
import { createManagedDesktopRelay } from "./managed-desktop.mjs";
import { RUST_BRIDGE_UNSUPPORTED, RUST_MISSING_BRIDGES, desktopServerBackend, ensureEnvironmentId, rustServerBinary, spawnRustServer, startServerChild } from "./rust-server-child.mjs";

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

test("the server child is Rust when a binary exists, else the Node fork with a log line", () => {
  const logs = [];
  const base = { resourcesPath: "/r", env: {}, dataDir: "/d", log: (m) => logs.push(m), forkNode: () => "node-child", spawnRust: (options) => ({ rust: options.binary }) };
  assert.deepEqual(startServerChild({ ...base, backend: "rust", binaryFor: () => "/r/omb-backend" }), { rust: "/r/omb-backend" });
  assert.equal(logs.length, 0);
  assert.equal(startServerChild({ ...base, backend: "rust", binaryFor: () => null }), "node-child");
  assert.match(logs.join("\n"), /omb-backend not found/);
  logs.length = 0;
  assert.equal(startServerChild({ ...base, backend: "node", binaryFor: () => assert.fail("not consulted") }), "node-child");
  assert.equal(logs.length, 0);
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
