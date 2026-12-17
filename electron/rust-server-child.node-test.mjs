import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { PassThrough } from "node:stream";
import test from "node:test";
import { desktopServerBackend, ensureEnvironmentId, rustServerBinary, spawnRustServer } from "./rust-server-child.mjs";

test("the Rust backend is the default and OMB_DESKTOP_BACKEND=node rolls back", () => {
  assert.equal(desktopServerBackend({}), "rust");
  assert.equal(desktopServerBackend({ OMB_DESKTOP_BACKEND: "rust" }), "rust");
  assert.equal(desktopServerBackend({ OMB_DESKTOP_BACKEND: "node" }), "node");
});

test("the binary comes from OMB_RUST_BIN, else the bundled resource, else nothing", () => {
  assert.equal(rustServerBinary({ resourcesPath: "/r", env: { OMB_RUST_BIN: "/x/omb-backend" }, exists: () => false }), "/x/omb-backend");
  assert.equal(rustServerBinary({ resourcesPath: "/r", env: {}, exists: (p) => p === path.join("/r", "omb-backend") }), path.join("/r", "omb-backend"));
  assert.equal(rustServerBinary({ resourcesPath: "/r", env: {}, exists: () => false }), null);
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

test("the owner token goes to stdin as one JSON line; other host messages are dropped", () => {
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
  child.postMessage({ type: "openmausbot:phone-secret-key", key: "k" });
  assert.equal(written.length, 1);
  assert.deepEqual(JSON.parse(written[0]), { type: "openmausbot:desktop-mutation-token", token: "abc", companionToken: null });
  assert.match(written[0], /\n$/);
  assert.equal(logs.length, 1);
  assert.match(logs[0], /openmausbot:phone-secret-key/);
  fs.rmSync(dir, { recursive: true, force: true });
});
