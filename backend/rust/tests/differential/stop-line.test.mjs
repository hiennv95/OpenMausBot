import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdtemp, readFile, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { importUpstream, launchVerificationServer } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";

const [{ environmentDescriptor }, { isStopCommand }, { currentTimeZone }] = await Promise.all([
  importUpstream("server/environment.ts"),
  importUpstream("server/room-holds.ts"),
  importUpstream("server/time-zone.ts"),
]);

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));

async function startRust(t, env) {
  const child = spawn(binary, [], { stdio: ["pipe", "pipe", "inherit"], env });
  t.after(() => waitForExit(child, { signal: "SIGTERM" }));
  const stdout = createInterface({ input: child.stdout });
  t.after(() => stdout.close());
  const address = await Promise.race([
    once(stdout, "line", { signal: AbortSignal.timeout(10_000) }).then(([line]) => line),
    once(child, "exit").then(([code, signal]) => assert.fail(`Rust exited before listening: ${code ?? signal}`)),
  ]);
  assert.match(address, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  return address.split(" ").at(-1);
}

function mulberry32(seed) {
  return () => {
    seed |= 0; seed = (seed + 0x6D2B79F5) | 0;
    let value = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    value = (value + Math.imul(value ^ (value >>> 7), 61 | value)) ^ value;
    return ((value ^ (value >>> 14)) >>> 0) / 4294967296;
  };
}

const ORACLE = [
  "stop", "Stop now!", "please stop", "STOP STOP", "cancel that", "abort", "halt it", "stop everything",
  "stopp", "alles stoppen", "Bitte stoppen!", "detener todo", "arrêter tout", "रोकें", "ferma tutto", "停止",
  "중지", "zatrzymaj wszystko", "parar agora", "остановить всё", "lütfen durdur", "зупинити", "dừng",
  "stoppen wir das Projekt?", "bitte nicht stoppen", "Stopp-Schild bestellen", "detener el servidor",
  "arrêter de fumer", "ferma il server", "停止服务", "dừng lại sau khi xong", "alles", "bitte", "todo",
  "`stopp`", "\"alles stoppen\"", "> alles stoppen",
  "@everyone stop", "@everyone alles stoppen", "@everyone-else stop", "@Ben stop", "stop @Todo",
  "/@everyone stop", "@everyone stop @Todo", "@everyoneplease stop",
];

function generatedCorpus() {
  const pick = (rand, items) => items[Math.floor(rand() * items.length)];
  const words = ["stop", "halt", "please", "now", "alles", "stoppen", "bitte", "banana", "server", "continue"];
  const rand = mulberry32(0xC0FFEE);
  const lines = [];
  for (let index = 0; index < 200; index += 1) {
    const count = 1 + Math.floor(rand() * 4);
    const line = Array.from({ length: count }, () => pick(rand, words)).join(" ");
    lines.push(rand() < 0.25 ? `@everyone ${line}` : line);
  }
  return lines;
}

test("Rust stop-line and time-zone match the Node implementation over HTTP", { timeout: 60_000 }, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-rust-stop-line-"));
  t.after(() => removeTempDir(root));
  await writeFile(join(root, "environment-id"), randomUUID());
  const base = await startRust(t, {
    OMB_DATA_DIR: root,
    OMB_DESKTOP_PARENT: "1",
    TZ: "Asia/Kolkata",
    OMB_ENVIRONMENT_LABEL: "Fixture",
    OMB_APP_VERSION: "9.9.9-test",
  });

  process.env.OMB_ENVIRONMENT_LABEL = "Fixture";
  process.env.OMB_APP_VERSION = "9.9.9-test";
  const environmentId = (await readFile(join(root, "environment-id"), "utf8")).trim();
  const descriptor = await fetch(`${base}/.well-known/openmausbot/environment`, {
    signal: AbortSignal.timeout(3_000),
  });
  assert.equal(descriptor.status, 200);
  assert.deepEqual(await descriptor.json(), environmentDescriptor({
    environmentId,
    desktopManaged: true,
  }));

  const post = async (body) => {
    const response = await fetch(`${base}/api/stop-line`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body,
      signal: AbortSignal.timeout(3_000),
    });
    return { status: response.status, body: await response.json() };
  };

  for (const text of [...ORACLE, ...generatedCorpus()]) {
    const expected = { stop: text.length <= 2_000 && isStopCommand(text) };
    assert.deepEqual(await post(JSON.stringify({ text })), { status: 200, body: expected }, text);
  }

  assert.deepEqual(await post(JSON.stringify({ text: 42 })), {
    status: 400,
    body: { error: "text must be a string" },
  });
  assert.deepEqual(await post("not json"), {
    status: 400,
    body: { error: "expected a small JSON body" },
  });
  assert.deepEqual(await post(""), {
    status: 400,
    body: { error: "text must be a string" },
  });
  assert.deepEqual(await post(JSON.stringify({ text: "x".repeat(9_000) })), {
    status: 400,
    body: { error: "expected a small JSON body" },
  });

  const zone = await fetch(`${base}/api/time-zone`, { signal: AbortSignal.timeout(3_000) });
  assert.equal(zone.status, 200);
  assert.deepEqual(await zone.json(), {
    timeZone: currentTimeZone({ TZ: "Asia/Kolkata" }),
    adopts: false,
  });

  const upstream = await launchVerificationServer({});
  t.after(() => upstream.close());
  const nodeSeats = await fetch(`${upstream.info.url}/api/seats`, {
    signal: AbortSignal.timeout(3_000),
  });
  const rustSeats = await fetch(`${base}/api/seats`, { signal: AbortSignal.timeout(3_000) });
  assert.equal(rustSeats.status, nodeSeats.status);
  assert.deepEqual(await rustSeats.json(), await nodeSeats.json());

  const put = await fetch(`${base}/api/time-zone`, {
    method: "PUT",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ timeZone: "Europe/London" }),
    signal: AbortSignal.timeout(3_000),
  });
  assert.equal(put.status, 409);
  assert.deepEqual(await put.json(), {
    error: "This computer tells time in its own time zone.",
  });
});
