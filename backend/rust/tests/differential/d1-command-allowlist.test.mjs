import assert from "node:assert/strict";
import { copyFile, readFile, realpath, stat } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { waitForExit } from "../../../../server/testing/cleanup.ts";
import { callers, fixture, normalize, owned, request } from "./d1-rig.mjs";

const skip = process.platform === "win32";
const TOKEN = "ghp_FAKEfakeFAKEfakeFAKEfakeFAKEfake1234";
const config = JSON.stringify({ instances: { main: { driver: "claudeAgent" }, plain: { driver: "pi" } } });
const rule = (command, more = {}) => ({ command, cwd: "/work", providerInstanceId: "main", ...more });

async function firstBot(server, owner) {
  const answer = await request(server.rust, "GET", "/api/bots", owned(owner));
  const body = JSON.parse(answer.text);
  return (Array.isArray(body) ? body : body.bots)[0];
}

/** The data folder differs between the two copies; it is the only text replaced before comparing. */
async function compare(t, server, steps) {
  const { owner, node, rust, root } = server;
  const data = { node: await realpath(node.dir), rust: await realpath(root) };
  const ids = { node: new Map(), rust: new Map() };
  const minted = { node: [], rust: [] };
  const statuses = [];
  for (const [method, path, body, as = "owner"] of steps) {
    const headers = Object.fromEntries(callers(owner))[as];
    const answers = {};
    for (const [side, target] of [["node", node], ["rust", rust]]) {
      const resolved = path.replace(/<id(\d+)>/g, (_, at) => minted[side][Number(at)] ?? "missing");
      const answer = await request(target, method, resolved, headers, body === undefined ? undefined : JSON.stringify(body));
      assert.ok(!answer.text.includes(TOKEN) && !answer.text.includes(owner), `${side} ${method} ${path} leaks a value`);
      for (const id of answer.text.match(/[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}/g) ?? []) {
        if (!minted[side].includes(id)) minted[side].push(id);
      }
      answers[side] = { status: answer.status, body: normalize(answer.text.replaceAll(data[side], "<data>"), ids[side]) };
    }
    assert.deepEqual(answers.rust, answers.node, `${method} ${path} ${JSON.stringify(body) ?? ""} as ${as}`);
    statuses.push(answers.rust.status);
  }
  return statuses;
}

test("every caller is answered at a bot's command rules exactly as pinned Node answers it", { skip, timeout: 300_000 }, async (t) => {
  const server = await fixture(t, { files: { "config.json": config } });
  const bot = await firstBot(server, server.owner);
  const base = `/api/bots/${bot.id}/command-allowlist`;
  const cases = [
    ["GET", base],
    ["GET", `${base}?threadId=${bot.threadId}`],
    ["GET", `${base}?threadId=`],
    ["GET", `${base}?threadId=no-such-task`],
    ["GET", "/api/bots/no-such-bot/command-allowlist"],
    ["POST", base, rule("npm test")],
    ["POST", base, rule("npm test")],
    ["POST", base, { command: "ls" }],
    ["POST", base, rule("ls", { cwd: "work" })],
    ["POST", base, rule("ls", { cwd: "/a/../b" })],
    ["POST", base, rule("ls", { providerInstanceId: " main" })],
    ["POST", base, rule("ls", { providerInstanceId: "plain" })],
    ["POST", base, rule("ls", { providerInstanceId: "no-such-instance" })],
    ["POST", base, rule(`curl -H 'Authorization: Bearer ${TOKEN}' https://example.com`)],
    ["POST", base, "not json"],
    ["POST", `${base}/x`],
    ["DELETE", base],
    ["DELETE", `${base}/<id0>`],
    ["DELETE", `${base}/<id0>`],
  ];
  const steps = [];
  for (const [method, path, body] of cases) for (const [who] of callers("x")) steps.push([method, path, body, who]);
  await compare(t, server, steps);
  assert.equal((await stat(join(server.root, "command-allowlist.json"))).mode & 0o777, 0o600);
});

test("rules pinned Node saved are listed and removed by Rust, and a damaged store is refused alike", { skip, timeout: 300_000 }, async (t) => {
  const first = await fixture(t, { files: { "config.json": config } });
  const bot = await firstBot(first, first.owner);
  const base = `/api/bots/${bot.id}/command-allowlist`;
  for (const command of ["npm test", "cargo check"]) {
    const saved = await request(first.node, "POST", base, owned(first.owner), JSON.stringify(rule(command)));
    assert.equal(saved.status, 200, saved.text);
  }
  const nodeView = JSON.parse((await request(first.node, "GET", base, owned(first.owner))).text);
  await first.node.close();
  await waitForExit(first.rust.child, { signal: "SIGTERM" });
  await copyFile(join(first.node.dir, "command-allowlist.json"), join(first.root, "command-allowlist.json"));

  const second = await fixture(t, { from: first.root });
  const rustView = JSON.parse((await request(second.rust, "GET", base, owned(second.owner))).text);
  assert.deepEqual(rustView.rules, nodeView.rules);
  const removed = await request(second.rust, "DELETE", `${base}/${nodeView.rules[0].id}`, owned(second.owner));
  assert.equal(removed.status, 200);
  assert.deepEqual(JSON.parse(removed.text).rules, nodeView.rules.slice(1));
  await second.node.close();
  await waitForExit(second.rust.child, { signal: "SIGTERM" });

  const third = await fixture(t, { from: second.root, files: { "command-allowlist.json": "{ not json" } });
  await compare(t, third, [
    ["GET", base],
    ["POST", base, rule("npm test")],
    ["DELETE", `${base}/${nodeView.rules[0].id}`],
  ]);
  assert.equal(await readFile(join(third.root, "command-allowlist.json"), "utf8"), "{ not json");
});
