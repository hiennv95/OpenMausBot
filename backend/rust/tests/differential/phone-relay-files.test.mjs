import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdtemp, readFile, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { importUpstream } from "../../../../verification/upstream-source.mjs";
import { removeTempDir } from "../../../../server/testing/cleanup.ts";

const { phoneRelayKey, PHONE_RELAY_KEY_FILE, PHONE_RELAY_PHONES_FILE } = await importUpstream("server/phone-relay.ts");
const example = process.env.OMB_RUST_PHONE_RELAY_FILES_BIN ?? fileURLToPath(new URL("../../target/release/examples/phone_relay_files", import.meta.url));
const rust = (...args) => spawnSync(example, args, { encoding: "utf8" });
const b64u = (bytes) => Buffer.from(bytes).toString("base64url");

test("the relay connection key one side made is the key the other side reads, and neither replaces it", async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-phone-relay-files-"));
  t.after(() => removeTempDir(root));
  const byNode = join(root, "node");
  const byRust = join(root, "rust");
  execFileSync("mkdir", [byNode, byRust]);

  const nodeKey = phoneRelayKey(byNode);
  const nodeFile = await readFile(join(byNode, PHONE_RELAY_KEY_FILE), "utf8");
  const readByRust = rust("key", byNode);
  assert.equal(readByRust.status, 0, readByRust.stderr);
  assert.equal(readByRust.stdout.trim(), b64u(nodeKey.publicKey));
  assert.equal(await readFile(join(byNode, PHONE_RELAY_KEY_FILE), "utf8"), nodeFile);

  const madeByRust = rust("key", byRust);
  assert.equal(madeByRust.status, 0, madeByRust.stderr);
  const rustFile = await readFile(join(byRust, PHONE_RELAY_KEY_FILE), "utf8");
  assert.equal((await stat(join(byRust, PHONE_RELAY_KEY_FILE))).mode & 0o777, (await stat(join(byNode, PHONE_RELAY_KEY_FILE))).mode & 0o777);
  assert.equal(b64u(phoneRelayKey(byRust).publicKey), madeByRust.stdout.trim());
  assert.equal(await readFile(join(byRust, PHONE_RELAY_KEY_FILE), "utf8"), rustFile);
  assert.match(rustFile, /^\{"v":1,"privateKey":"[A-Za-z0-9_-]{43}"\}\n$/);
  assert.equal(rustFile.length, nodeFile.length);

  for (const broken of ['{"v":2,"privateKey":"AAAA"}', "not json", '{"v":1,"privateKey":"AAAA"}']) {
    await writeFile(join(byRust, PHONE_RELAY_KEY_FILE), broken);
    assert.throws(() => phoneRelayKey(byRust), /not a connection key|JSON/);
    assert.equal(rust("key", byRust).status, 1);
    assert.equal(await readFile(join(byRust, PHONE_RELAY_KEY_FILE), "utf8"), broken);
  }
});

test("the relay phone list is written as pinned Node writes it", async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-phone-relay-phones-"));
  t.after(() => removeTempDir(root));
  const ids = ["session-one", "session-two"];
  assert.equal(rust("write-phones", root, JSON.stringify(ids)).status, 0);
  // `savePhones` in pinned server/phone-relay.ts.
  assert.equal(await readFile(join(root, PHONE_RELAY_PHONES_FILE), "utf8"), `${JSON.stringify({ v: 1, phones: [...new Set(ids)] })}\n`);
  assert.equal((await stat(join(root, PHONE_RELAY_PHONES_FILE))).mode & 0o777, 0o600);
  assert.deepEqual(JSON.parse(rust("phones", root).stdout), ids);
});
