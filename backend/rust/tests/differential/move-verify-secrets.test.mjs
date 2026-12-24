import assert from "node:assert/strict";
import { existsSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { SERVERS, callers, fetchBoth, view } from "./cloud-send-callers.mjs";

const VERIFY = "/api/cloud-send/verify-secrets";
const owner = "admin phone";
const NONCE = "a".repeat(43);
/** A value made here and never a real one: built from parts, so no token-shaped literal is in the file. */
const fake = (name) => ["fake", name, "made", "by", "the", "test"].join("-");

const started = (t, format, config = () => ({}), files = () => ({})) => callers(t, format, { names: ["one"], config, files });

async function ask(found, caller, body, label = "") {
  const raw = typeof body === "string" ? body : JSON.stringify(body);
  const [theirs, ours] = await fetchBoth(found, caller, "POST", VERIFY, raw);
  const [want, got] = [view(found.sides[0], theirs), view(found.sides[1], ours)];
  return { want, got, label };
}

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`the fingerprints of saved credentials, when none is saved, format ${format}, ${server}`, { timeout: 900_000 }, async (t) => {
    const found = await started(t, format, config);

    await t.test("every kind of caller is answered alike, on every method", async () => {
      for (const caller of found.who) {
        for (const body of [{ nonce: NONCE }, {}, "not json"]) {
          const { want, got } = await ask(found, caller, body);
          assert.deepEqual(got, want, `${caller} ${JSON.stringify(body)}`);
        }
        for (const method of ["GET", "PUT", "PATCH", "DELETE"]) {
          const [theirs, ours] = await fetchBoth(found, caller, method, VERIFY, method === "GET" ? undefined : "{}");
          assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), `${caller} ${method}`);
        }
      }
    });

    if (server !== "one owner") return;

    await t.test("a nonce is taken or refused as Node does, and nothing is answered but an empty list", async () => {
      const nonces = [NONCE, "a".repeat(42), "a".repeat(44), "A-_z09".repeat(7) + "ab", "a".repeat(128), "a".repeat(129), `${"a".repeat(42)}+`, `${"a".repeat(42)}=`, `${"a".repeat(42)} `, `${"a".repeat(42)}é`, "", 5, null, ["a"], { x: 1 }];
      let served = 0;
      for (const nonce of nonces) {
        for (const body of [{ nonce }, { nonce, more: 1 }]) {
          const { want, got } = await ask(found, owner, body);
          assert.deepEqual(got, want, JSON.stringify(body).slice(0, 80));
          if (want.status === 200) { served++; assert.deepEqual(want.body, { v: 1, vault: 1, secrets: {} }); }
        }
      }
      assert.ok(served >= 8, `${served} answered`);
      for (const body of [{}, [], null, "x", 1, { nonce: NONCE.slice(1) }, "", "not json", "{", JSON.stringify({ nonce: NONCE, pad: "x".repeat(5000) }), JSON.stringify({ nonce: NONCE, pad: "x".repeat(3900) })]) {
        const { want, got } = await ask(found, owner, body);
        assert.deepEqual(got, want, typeof body === "string" ? body.slice(0, 40) : JSON.stringify(body));
      }
    });

    await t.test("a vault file is a credential that may be held, and Rust refuses whole where it cannot say", async () => {
      const dir = found.sides[1].dir;
      for (const name of ["logins.json.enc", "member-secrets.json.enc"]) {
        writeFileSync(join(dir, name), "");
        const { got } = await ask(found, owner, { nonce: NONCE });
        assert.equal(got.status, 501, name);
        assert.match(got.body.error, /not available on this server yet/u);
        assert.equal(JSON.stringify(got).includes(fake("x")), false);
        (await import("node:fs")).rmSync(join(dir, name));
      }
      assert.equal(existsSync(join(dir, "logins.json.enc")), false);
    });
  });
}

for (const format of [2, 3]) {
  test(`a credential in the settings is fingerprinted by Node and refused whole by Rust, which says nothing of it, format ${format}`, { timeout: 900_000 }, async (t) => {
    const settings = [
      { groq: { key: fake("groq") } },
      { openai: { key: fake("openai") }, mistral: { key: fake("mistral") } },
      { mcpServers: { tool: { command: "npx", args: ["a-tool"], env: { SECRET_SETTING: fake("env") }, enabled: true } } },
      { composio: { apiKey: fake("composio"), userId: "user-1" } },
    ];
    for (const one of settings) {
      const found = await started(t, format, () => one);
      const { want, got } = await ask(found, owner, { nonce: NONCE });
      assert.equal(want.status, 200, "Node fingerprints what is saved");
      assert.ok(Object.keys(want.body.secrets).length >= 1, Object.keys(one).join());
      assert.equal(got.status, 501, Object.keys(one).join());
      const said = JSON.stringify(got);
      for (const value of JSON.stringify(one).match(/fake-[a-z]+-made-by-the-test/gu) ?? []) assert.equal(said.includes(value), false, "no credential is echoed");
      assert.match(got.body.error, /not available on this server yet/u);
    }
  });
}
