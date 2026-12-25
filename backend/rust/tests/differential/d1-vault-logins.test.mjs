import assert from "node:assert/strict";
import { copyFile, readFile, stat } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { waitForExit } from "../../../../server/testing/cleanup.ts";
import { assertNoLeak, callers, fixture, normalize, owned, request } from "./d1-rig.mjs";

const skip = process.platform === "win32";
const VALUE = "fake-crm-token-0123456789abcdef";
const NEW_VALUE = "fake-crm-token-fedcba9876543210";
const PASSWORD = "fake-password-9876-zyxw";
const TOTP = "JBSWY3DPEHPK3PXP";
const VALUES = [VALUE, NEW_VALUE, PASSWORD, TOTP];
const MISSING = "0123abcd-0123-4567-89ab-0123456789ab";

/** Each step runs on both servers in order; ids each server mints are named by their order of first sight. */
async function sameSequence(t, steps, server) {
  const { root, owner, node, rust } = server ?? await fixture(t);
  const ids = { node: new Map(), rust: new Map() };
  const minted = { node: [], rust: [] };
  for (const [method, path, body, as = "owner"] of steps) {
    const headers = Object.fromEntries(callers(owner))[as];
    const answers = {};
    for (const [side, target] of [["node", node], ["rust", rust]]) {
      const resolved = path.replace(/<id(\d+)>/g, (_, at) => minted[side][Number(at)] ?? MISSING);
      const answer = await request(target, method, resolved, headers, body === undefined ? undefined : JSON.stringify(body));
      assertNoLeak(`${side} ${method} ${path} as ${as}`, answer.text, { root, owner, values: VALUES });
      for (const id of answer.text.match(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g) ?? []) {
        if (!minted[side].includes(id)) minted[side].push(id);
      }
      answers[side] = { status: answer.status, cache: answer.cache, body: normalize(answer.text, ids[side]) };
    }
    assert.deepEqual(answers.rust, answers.node, `${method} ${path} ${JSON.stringify(body) ?? ""} as ${as}`);
  }
  return { root, owner, node, rust };
}

test("every caller is answered at the Vault and logins exactly as pinned Node answers it", { skip, timeout: 300_000 }, async (t) => {
  const cases = [
    ["GET", "/api/vault"],
    ["GET", "/api/logins"],
    ["GET", "/api/vault/secrets"],
    ["POST", "/api/vault/secrets", { name: "CRM token", value: VALUE }],
    ["POST", "/api/vault/secrets", { name: "", value: VALUE }],
    ["POST", "/api/vault/secrets", { name: "x".repeat(81), value: VALUE }],
    ["POST", "/api/vault/secrets", { name: "CRM token", value: "  " }],
    ["POST", "/api/vault/secrets", { name: "CRM token", value: VALUE, bots: ["no-such-bot"] }],
    ["POST", "/api/vault/secrets", { name: "CRM token", value: VALUE, id: "not-an-id" }],
    ["PATCH", `/api/vault/secrets/${MISSING}`, { name: "Other" }],
    ["DELETE", `/api/vault/secrets/${MISSING}`],
    ["PUT", "/api/vault/secrets"],
    ["POST", "/api/logins", { site: "accounts.example.com", username: "me", password: PASSWORD }],
    ["POST", "/api/logins", { site: "intranet", password: PASSWORD }],
    ["POST", "/api/logins", { site: "example.com" }],
    ["POST", "/api/logins", { site: "example.com", password: PASSWORD, totp: "not base32!" }],
    ["POST", "/api/logins", { site: "example.com", password: PASSWORD, exactHost: "yes" }],
    ["PATCH", `/api/logins/${MISSING}`, { username: "you" }],
    ["DELETE", `/api/logins/${MISSING}`],
    ["GET", "/api/vault/1password"],
    ["POST", "/api/vault/1password/connect", { token: "not-a-token" }],
    ["POST", "/api/vault/1password/check", { token: "" }],
    ["DELETE", "/api/vault/1password"],
  ];
  const steps = [];
  for (const [method, path, body] of cases) for (const [who] of callers("x")) steps.push([method, path, body, who]);
  await sameSequence(t, steps);
});

test("saving, changing and removing secrets and logins matches pinned Node and never echoes a value", { skip, timeout: 300_000 }, async (t) => {
  const { root, node, rust } = await sameSequence(t, [
    ["POST", "/api/vault/secrets", { name: "CRM token", value: VALUE }],
    ["POST", "/api/vault/secrets", { name: "crm  TOKEN", value: NEW_VALUE }],
    ["GET", "/api/vault"],
    ["PATCH", "/api/vault/secrets/<id0>", { name: "CRM key", value: NEW_VALUE, bots: "all" }],
    ["POST", "/api/logins", { site: "https://Accounts.Example.com/login", username: " me ", password: PASSWORD, totp: TOTP }],
    ["POST", "/api/logins", { site: "accounts.example.com", username: "me", password: PASSWORD }],
    ["GET", "/api/vault"],
    ["GET", "/api/logins"],
    ["PATCH", "/api/logins/<id1>", { username: "you", exactHost: true }],
    ["DELETE", "/api/logins/<id1>"],
    ["DELETE", "/api/vault/secrets/<id0>"],
    ["GET", "/api/vault"],
  ]);
  for (const name of ["logins.json.enc", "logins-key"]) {
    assert.equal((await stat(join(root, name))).mode & 0o777, 0o600, `Rust ${name}`);
    assert.equal((await stat(join(node.dir, name))).mode & 0o777, 0o600, `Node ${name}`);
  }
  await waitForExit(rust.child, { signal: "SIGTERM" });
});

test("a Vault pinned Node sealed is read by Rust, and one Rust sealed is read by pinned Node", { skip, timeout: 300_000 }, async (t) => {
  const first = await fixture(t);
  const write = [
    ["POST", "/api/vault/secrets", { name: "CRM token", value: VALUE }],
    ["POST", "/api/logins", { site: "accounts.example.com", username: "me", password: PASSWORD, totp: TOTP }],
  ];
  for (const [method, path, body] of write) {
    const answer = await request(first.node, method, path, owned(first.owner), JSON.stringify(body));
    assert.equal(answer.status, 201, answer.text);
  }
  const nodeView = await request(first.node, "GET", "/api/vault", owned(first.owner));
  await first.node.close();
  await waitForExit(first.rust.child, { signal: "SIGTERM" });
  for (const name of ["logins.json.enc", "logins-key"]) await copyFile(join(first.node.dir, name), join(first.root, name));

  const second = await fixture(t, { from: first.root });
  const rustView = await request(second.rust, "GET", "/api/vault", owned(second.owner));
  assert.equal(rustView.status, 200);
  assert.deepEqual(JSON.parse(rustView.text), JSON.parse(nodeView.text), "Rust reads what Node sealed");
  const replaced = await request(second.rust, "POST", "/api/vault/secrets", owned(second.owner), JSON.stringify({ name: "Second", value: NEW_VALUE }));
  assert.equal(replaced.status, 201, replaced.text);
  const rustAfter = await request(second.rust, "GET", "/api/vault", owned(second.owner));
  await second.node.close();
  await waitForExit(second.rust.child, { signal: "SIGTERM" });

  const third = await fixture(t, { from: second.root });
  const nodeAfter = await request(third.node, "GET", "/api/vault", owned(third.owner));
  assert.equal(nodeAfter.status, 200);
  assert.deepEqual(JSON.parse(nodeAfter.text), JSON.parse(rustAfter.text), "Node reads what Rust sealed");
  for (const answer of [nodeView, rustView, rustAfter, nodeAfter]) {
    assertNoLeak("cross read", answer.text, { root: first.root, owner: first.owner, values: VALUES });
  }
});

test("a Vault file neither server can open is refused the same way and left as it was", { skip, timeout: 180_000 }, async (t) => {
  const damaged = Buffer.alloc(64, 7);
  const { root, owner, node, rust } = await fixture(t, { files: { "logins.json.enc": damaged, "logins-key": "0".repeat(64) + "\n" } });
  await sameSequence(t, [
    ["GET", "/api/vault"],
    ["POST", "/api/vault/secrets", { name: "CRM token", value: VALUE }],
    ["POST", "/api/logins", { site: "example.com", password: PASSWORD }],
  ], { root, owner, node, rust });
  assert.deepEqual(await readFile(join(root, "logins.json.enc")), damaged);
  assert.deepEqual(await readFile(join(node.dir, "logins.json.enc")), damaged);
});
