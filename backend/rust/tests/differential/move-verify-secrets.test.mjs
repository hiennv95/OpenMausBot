import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { promisify } from "node:util";
import { upstreamPath } from "../../../../verification/upstream-source.mjs";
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
  test(`a credential in the settings is fingerprinted as Node does, or refused whole, format ${format}`, { timeout: 900_000 }, async (t) => {
    const served = [
      { groq: { key: fake("groq") } },
      { openai: { key: fake("openai") }, mistral: { key: ` ${fake("mistral")}\n` } },
      { xai: { key: fake("xai"), url: "https://api.example.test/v1" }, meta: { key: fake("meta"), url: "http://localhost:9" }, groq: { key: fake("g"), url: " " } },
      { anthropic: { key: fake("anthropic"), url: "https://proxy.example.test" }, openrouter: { key: fake("openrouter") }, cerebras: { key: "" } },
      { anthropic: { key: fake("anthropic"), url: "http://10.0.0.5:1" }, greenference: { key: fake("green") }, modelgo: { key: fake("modelgo") } },
      { composio: { apiKey: fake("composio"), userId: "user-1" } },
      { composio: { apiKey: ["uak", fake("personal")].join("_"), userId: "user-1" } },
      { composio: { apiKey: fake("composio") } },
      { instances: {} },
      { mcpServers: {
        tool: { command: "npx", args: ["a-tool"], env: { SECRET_SETTING: fake("env") }, enabled: true },
        web: { url: "https://mcp.example.test", headers: { Authorization: ` ${fake("header")}\n` }, oauth: { clientId: "app", clientSecret: fake("client") } },
        plain: { type: "sse", url: "https://mcp.example.test/sse" },
        "Not Valid": { command: "x", env: { A: fake("invalid") } },
      } },
      { openaiCompat: { key: ` ${fake("compat")} `, url: "https://api.example.test", model: "m", provider: "", other: "x" } },
      { openaiCompat: { key: fake("compat"), url: "http://10.0.0.1" }, opencodeGo: { apiKey: fake("opencode") } },
      { opencodeGo: { apiKey: fake("opencode"), providerKeys: {} } },
      { opencodeGo: { providerKeys: { OTHER_API_KEY: fake("provider") } } },
    ];
    for (const one of served) {
      const found = await started(t, format, () => one);
      const { want, got } = await ask(found, owner, { nonce: NONCE });
      assert.equal(want.status, 200, "Node fingerprints what is saved");
      assert.deepEqual(got, want, JSON.stringify(Object.keys(one)));
      const said = JSON.stringify(got);
      for (const value of JSON.stringify(one).match(/fake-[a-z]+-made-by-the-test/gu) ?? []) assert.equal(said.includes(value), false, "no credential is echoed");
    }
    const refused = [
      { mcpServers: { tool: { command: "npx", runsOn: { environmentId: "env-1", label: "Box" }, env: { A: fake("env") } } } },
      { openaiCompat: { key: fake("compat"), customHeaders: {} } },
    ];
    for (const one of refused) {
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

/** Which credentials pinned Node fingerprints with only this variable set and nothing saved. The fixture server drops such
 * variables on purpose, so Node's own functions are asked. */
async function fingerprinted(t, name) {
  const dir = mkdtempSync(join(tmpdir(), "omb-variables-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  writeFileSync(join(dir, "config.json"), JSON.stringify(name === "COMPOSIO_API_KEY" ? { composio: { userId: "user-1" } } : {}));
  const script = `
    const { loadConfig } = await import(${JSON.stringify(upstreamPath("server/config.ts"))});
    const { connectionFingerprints } = await import(${JSON.stringify(upstreamPath("server/cloud-connections.ts"))});
    process.stdout.write(JSON.stringify(Object.keys(connectionFingerprints(${JSON.stringify(NONCE)}, { config: loadConfig() }))));`;
  const { stdout } = await promisify(execFile)(process.execPath, ["--experimental-strip-types", "--input-type=module", "--eval", script],
    { env: { PATH: process.env.PATH, HOME: dir, OMB_DATA_DIR: dir, ...(name ? { [name]: fake("variable") } : {}) }, timeout: 30_000 });
  return JSON.parse(stdout);
}

test("a credential Node takes from its environment is refused whole by Rust", { timeout: 900_000 }, async (t) => {
  const variables = [...readFileSync(new URL("../../src/cloud_send/kinds.rs", import.meta.url), "utf8").match(/CREDENTIAL_VARIABLES: [^=]+= \[([^\]]+)\]/u)[1].matchAll(/"([A-Z_]+)"/gu)].map((found) => found[1]);
  assert.deepEqual(await fingerprinted(t, null), []);
  for (const name of variables) assert.equal((await fingerprinted(t, name)).length, 1, name);
  const read = [...readFileSync(upstreamPath("server/config.ts"), "utf8").matchAll(/process\.env\.([A-Z][A-Z0-9_]*(?:KEY|TOKEN)) !== undefined|\["\w+", "([A-Z][A-Z0-9_]*KEY)"\]/gu)].map((found) => found[1] ?? found[2]);
  for (const name of new Set(read)) if (!variables.includes(name)) assert.deepEqual(await fingerprinted(t, name), [], `${name} is missing from CREDENTIAL_VARIABLES`);
  const found = await callers(t, 3, { names: ["one"], rustEnv: { OMB_GROQ_API_KEY: fake("variable") } });
  const { got } = await ask(found, owner, { nonce: NONCE });
  assert.equal(got.status, 501);
  assert.equal(JSON.stringify(got).includes(fake("variable")), false);
});
