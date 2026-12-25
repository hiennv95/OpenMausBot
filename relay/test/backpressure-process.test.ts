// Backpressure seen from outside the relay process, so the same checks hold for `node src/main.ts` and for the binary
// named by RELAY_BIN: a reader that stops makes the relay stop taking the other side's bytes, and nothing is lost.
import assert from "node:assert/strict";
import { createHash, randomBytes } from "node:crypto";
import { performance } from "node:perf_hooks";
import { after, before, describe, test } from "node:test";
import { keysJson, sleep, spawnRelay, splicedPair, testKey, type Client, type SpawnedRelay } from "./helpers.ts";

const CHUNK = 60_000;
const MiB = 1024 * 1024;
const TOTAL = 24 * MiB;
const METRICS_TOKEN = randomBytes(24).toString("base64url");
const key = testKey();
let relay: SpawnedRelay;

before(async () => {
  relay = await spawnRelay({ RELAY_NODE: "relay3", RELAY_TOKEN_KEYS: keysJson(key), RELAY_METRICS_TOKEN: METRICS_TOKEN });
});

after(async () => {
  await relay.stop();
});

async function until(check: () => boolean | Promise<boolean>, timeoutMs: number, what: string): Promise<void> {
  const stop = performance.now() + timeoutMs;
  while (!(await check())) {
    if (performance.now() > stop) throw new Error(`timed out waiting for ${what}`);
    await sleep(20);
  }
}

async function pauses(): Promise<number> {
  const text = await (await fetch(`${relay.httpUrl}/metrics`, { headers: { authorization: `Bearer ${METRICS_TOKEN}` } })).text();
  const line = text.split("\n").find((row) => row.startsWith("relay_backpressure_pauses_total "));
  return line ? Number(line.split(" ")[1]) : 0;
}

/** The sender writes 24 MiB to a reader that has stopped: the sender keeps most of it, and once the reader resumes
 * every byte arrives in order. */
async function stalled(sender: Client, reader: Client): Promise<void> {
  const before = await pauses();
  reader.ws.pause();
  const sent = createHash("sha256");
  for (let offset = 0; offset < TOTAL; offset += CHUNK) {
    const chunk = randomBytes(Math.min(CHUNK, TOTAL - offset));
    sent.update(chunk);
    sender.sendBinary(chunk);
  }
  await until(async () => (await pauses()) > before, 5_000, "the relay to pause the sender");
  await sleep(500);
  assert.ok(sender.ws.bufferedAmount > 8 * MiB, `the sender still holds ${sender.ws.bufferedAmount} bytes it could not send`);
  const received = createHash("sha256");
  let bytes = 0;
  reader.ws.on("message", (chunk: Buffer) => {
    received.update(chunk);
    bytes += chunk.length;
  });
  reader.ws.resume();
  await until(() => bytes >= TOTAL, 30_000, "every byte at the reader");
  assert.equal(bytes, TOTAL);
  assert.equal(received.digest("hex"), sent.digest("hex"));
  await until(() => sender.ws.bufferedAmount === 0, 5_000, "the sender to drain");
}

describe("backpressure from outside the process", () => {
  test("a phone that stops reading holds the host back, and every byte arrives in order", async () => {
    const { phone, data, host } = await splicedPair(relay.url, key);
    await stalled(data, phone);
    for (const client of [phone, data, host.control]) client.ws.close();
  });

  test("a host that stops reading holds the phone back the same way", async () => {
    const { phone, data, host } = await splicedPair(relay.url, key);
    await stalled(phone, data);
    for (const client of [phone, data, host.control]) client.ws.close();
  });
});
