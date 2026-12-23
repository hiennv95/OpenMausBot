import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { importUpstream, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { openSse } from "../../../../server/testing/sse.ts";
import { freePortBlock } from "../../../../server/testing/ports.ts";
import { verificationServerArgs, verificationServerEnvironment } from "../../../../scripts/control-omb.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

const binary = process.env.OMB_RUST_DISPATCH_BIN ?? process.env.OMB_RUST_BIN
  ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const seeder = fileURLToPath(new URL("../fixtures/agents-roster.mjs", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
const run = promisify(execFile);
const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";

async function call(server, method, path, body, headers) {
  const response = await fetch(server.url + path, {
    method, signal: AbortSignal.timeout(10_000),
    headers: headers ?? { [ownerHeader]: server.owner, origin: server.url, "content-type": "application/json" },
    ...(body !== undefined ? { body: typeof body === "string" ? body : JSON.stringify(body) } : {}),
  });
  const text = await response.text();
  let parsed = text;
  try {
    parsed = text ? JSON.parse(text) : null;
  } catch {}
  return { status: response.status, body: parsed };
}

async function startRust(children, dir, owner, env) {
  const child = spawn(binary, [], { stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: dir, OMB_DESKTOP_PARENT: "1", OMB_CLAUDE_DISPATCH: "1", ...env } });
  children.push(child);
  const stdout = createInterface({ input: child.stdout });
  child.once("close", () => stdout.close());
  const [line] = await Promise.race([
    once(stdout, "line", { signal: AbortSignal.timeout(10_000) }),
    once(child, "exit").then(([code, signal]) => assert.fail(`Rust exited before listening: ${code ?? signal}`)),
  ]);
  const url = line.split(" ").at(-1);
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  await waitFor(async () => (await call({ url }, "GET", "/api/auth/session", undefined, {
    origin: url, "sec-fetch-site": "same-origin", [ownerHeader]: owner,
  })).status === 200, 3_000);
  return { child, url, owner };
}

async function startNode(children, dir, owner) {
  const port = await freePortBlock([0, 1]);
  const env = verificationServerEnvironment({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", OMB_VERIFY_LOOPBACK_ONLY: "1",
  }, dir, port);
  const source = upstreamPath(".");
  const child = spawn(process.execPath, verificationServerArgs(env, source), { cwd: source, env, stdio: ["ignore", "ignore", "inherit"] });
  children.push(child);
  const url = `http://127.0.0.1:${port}`;
  await waitFor(async () => {
    assert.equal(child.exitCode, null, "pinned Node exited before serving the workspace");
    return (await call({ url }, "GET", "/api/health").catch(() => null))?.body?.pid === child.pid;
  }, 20_000);
  return { child, url, owner };
}

/** Starts one side on a workspace of `spec.bots` (the first asks), holds a turn open, and hands back that turn's tokens. */
async function rig(t, side, spec) {
  const root = await mkdtemp(join(tmpdir(), `omb-agents-${side}-`));
  const children = [];
  const streams = [];
  t.after(async () => {
    streams.forEach((stream) => stream.close());
    await Promise.all(children.map((child) => waitForExit(child, { signal: "SIGTERM" })));
    await removeTempDir(root);
  });
  const dir = join(root, "workspace");
  await mkdir(dir);
  const seeded = await run(process.execPath, [seeder, dir, JSON.stringify(spec)], {
    env: { HOME: dir, OMB_DATA_DIR: dir, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 30_000,
  });
  const ids = JSON.parse(seeded.stdout.trim().split("\n").at(-1));
  await writeFile(join(dir, "environment-id"), randomUUID());
  const asker = ids[spec.bots[0].key];
  const owner = randomBytes(32).toString("base64url");
  const cli = join(root, "claude");
  const capture = join(root, "capture");
  const finish = join(root, "finish");
  await mkdir(capture);
  const executable = [process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(quote).join(" ");
  await writeFile(cli, [
    "#!/bin/sh",
    `settings=$(printf '%s\\n' "$@" | /usr/bin/awk 'seen{print;exit} /^--settings$/{seen=1}')`,
    `mcp=$(printf '%s\\n' "$@" | /usr/bin/awk 'seen{print;exit} /^--mcp-config$/{seen=1}')`,
    'case "$*" in *stream-json*)',
    '  if [ -n "$settings" ]; then',
    `  /bin/cp "$mcp" ${quote(join(capture, "mcp.json"))}`,
    '  waited=0',
    '  while [ -n "$OMB_HOOK_TOKEN_FILE" ] && [ ! -s "$OMB_HOOK_TOKEN_FILE" ] && [ "$waited" -lt 100 ]; do /bin/sleep 0.05; waited=$((waited + 1)); done',
    `  [ -n "$OMB_HOOK_TOKEN_FILE" ] && /bin/cp "$OMB_HOOK_TOKEN_FILE" ${quote(join(capture, "token"))}`,
    '  fi',
    "  ;;",
    "esac",
    "export FAKE_CLAUDE_MODE=slow FAKE_CLAUDE_TOOL_CALLS='[]'",
    `export FAKE_CLAUDE_SLOW_FINISH_GATE=${quote(finish)}`,
    `exec ${executable} "$@"`,
    "",
  ].join("\n"), { mode: 0o700 });
  await writeFile(join(dir, "config.json"), JSON.stringify({
    instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } },
  }));
  await mkdir(join(dir, "tmp"), { recursive: true });
  const server = side === "node"
    ? await startNode(children, dir, owner)
    : await startRust(children, dir, owner, { HOME: root, PATH: process.env.PATH });
  const stream = await openSse(server.url + "/api/events?frames=thread", { [ownerHeader]: owner, "sec-fetch-site": "same-origin" });
  streams.push(stream);
  await stream.until((frame) => frame.kind === "hello");
  const sent = await call(server, "POST", `/api/bots/${asker.bot}/messages`, { threadId: asker.thread, text: "List the team.", sendId: randomUUID() });
  assert.equal(sent.status, 202, JSON.stringify(sent.body));
  await stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === asker.thread && frame.event.type === "turn.started");
  await waitFor(() => stat(join(capture, "token")).then(() => true, () => false), 15_000);
  const mcp = JSON.parse(await readFile(join(capture, "mcp.json"), "utf8")).mcpServers;
  mcp.agents ??= { env: { OMB_COMMS_TOKEN: "absent" } };
  const names = new Map(Object.entries(ids).flatMap(([key, one]) => [[one.bot, key], [one.thread, `${key}:thread`]]));
  const named = (value) => JSON.parse(JSON.stringify(value).replace(/[0-9a-f-]{36}/g, (id) => names.get(id) ?? id));
  const agent = (path, authorization = `Bearer ${mcp.agents.env.OMB_COMMS_TOKEN}`, method = "GET", body) => fetch(server.url + path, {
    method, signal: AbortSignal.timeout(10_000),
    headers: { ...(authorization ? { authorization } : {}), ...(body === undefined ? {} : { "content-type": "application/json" }) },
    ...(body === undefined ? {} : { body: typeof body === "string" ? body : JSON.stringify(body) }),
  }).then(async (response) => {
    const text = await response.text();
    return named({ status: response.status, body: text ? JSON.parse(text) : null });
  });
  const tools = (name, argumentsOf = {}, { token, url } = {}) => new Promise((resolve, reject) => {
    const env = { ...mcp.agents.env, PATH: process.env.PATH, HOME: tmpdir(), ...(token ? { OMB_COMMS_TOKEN: token } : {}), ...(url ? { OMB_HARNESS_URL: url } : {}) };
    const [command, args, cwd] = side === "node"
      ? [process.execPath, [upstreamPath("server/drivers/agents-proxy.ts")], upstreamPath(".")]
      : [binary, ["mcp", "agents"], root];
    const child = spawn(command, args, { cwd, env, stdio: ["pipe", "pipe", "inherit"] });
    const timer = setTimeout(() => { child.kill(); reject(new Error(`no answer to ${name}`)); }, 20_000);
    let out = "";
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      out += chunk;
      const lines = out.split("\n").slice(0, -1).filter(Boolean);
      const answer = lines.map((line) => JSON.parse(line)).find((frame) => frame.id === 2);
      if (!answer) return;
      clearTimeout(timer);
      child.kill();
      resolve(named(answer));
    });
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: {} }) + "\n");
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id: 2, method: "tools/call", params: { name, arguments: argumentsOf } }) + "\n");
  });
  const turn = async (key) => {
    await rm(join(capture, "token"), { force: true });
    await rm(finish, { force: true });
    const target = ids[key];
    const sent = await call(server, "POST", `/api/bots/${target.bot}/messages`, { threadId: target.thread, text: "Next.", sendId: randomUUID() });
    assert.equal(sent.status, 202, JSON.stringify(sent.body));
    await waitFor(() => stat(join(capture, "token")).then(() => true, () => false), 15_000);
    const env = JSON.parse(await readFile(join(capture, "mcp.json"), "utf8")).mcpServers.agents.env;
    assert.equal(env.OMB_BOT_ID, target.bot);
    return `Bearer ${env.OMB_COMMS_TOKEN}`;
  };
  return {
    ids, agent, named, server, finish, tools, turn, dir,
    after: async (action) => {
      await rm(join(capture, "token"), { force: true });
      await rm(finish, { force: true });
      await action();
      await waitFor(() => stat(join(capture, "token")).then(() => true, () => false), 15_000);
      return `Bearer ${JSON.parse(await readFile(join(capture, "mcp.json"), "utf8")).mcpServers.agents.env.OMB_COMMS_TOKEN}`;
    },
    done: async (thread) => {
      await writeFile(finish, "ok");
      await stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === thread && frame.event.type === "turn.completed", 15_000);
    },
    hooks: `Bearer ${(await readFile(join(capture, "token"), "utf8")).trim()}`,
    token: `Bearer ${mcp.agents.env.OMB_COMMS_TOKEN}`,
    end: async () => {
      await writeFile(finish, "ok");
      await stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === asker.thread && frame.event.type === "turn.completed", 15_000).catch(() => undefined);
    },
  };
}

async function both(t, spec, trace) {
  const [node, rust] = await Promise.all(["node", "rust"].map(async (side) => trace(await rig(t, side, spec))));
  return { node, rust };
}

const bot = (key, fields = {}) => ({ key, name: key, ...fields });

const askers = async (rigged) => ({
  list: await rigged.agent("/api/internal/agents"),
  noToken: await rigged.agent("/api/internal/agents", null),
  forged: await rigged.agent("/api/internal/agents", `Bearer ${"ab".repeat(32)}`),
  hooksToken: await rigged.agent("/api/internal/agents", rigged.hooks),
  selfOwn: (await rigged.agent(`/api/internal/agents?self=${rigged.ids.asker.bot}`)).status,
  selfOther: await rigged.agent(`/api/internal/agents?self=${rigged.ids.peer.bot}`),
  botIdOther: await rigged.agent(`/api/internal/agents?botId=${rigged.ids.peer.bot}`),
  threadOther: await rigged.agent(`/api/internal/agents?fromThreadId=${rigged.ids.peer.thread}`),
  hooksOnly: await rigged.agent("/api/internal/hook", rigged.token),
});

test("GET /api/internal/agents lists the reachable bots and refuses a wrong caller like pinned Node", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const spec = {
    bots: [
      bot("asker", { section: "Ops", title: "Lead", description: "Asks" }),
      bot("peer", { section: "Ops", title: "Analyst", description: "x".repeat(300) }),
      bot("elsewhere", { section: "Zeta" }),
      bot("general"),
      bot("archived", { patch: { hidden: true } }),
      bot("late", { section: " ops " }),
    ],
  };
  const { node, rust } = await both(t, spec, askers);
  assert.equal(node.list.status, 200, JSON.stringify(node.list));
  assert.deepEqual(node.list.body.bots.map((one) => one.id), ["peer", "general", "maus", "late", "elsewhere"]);
  assert.equal(node.noToken.status, 401);
  assert.equal(node.hooksToken.status, 403);
  assert.deepEqual(rust, node);
});

test("a closed or chief-only department rule narrows the list like pinned Node", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const bots = [
    bot("asker", { section: "Ops", patch: { chiefOfStaff: true } }),
    bot("peer", { section: "Ops" }),
    bot("elsewhere", { section: "Zeta" }),
    bot("chief", { section: "Zeta", patch: { chiefOfStaff: true } }),
    bot("managed", { section: "Yard", patch: { chiefOfStaff: true, managedSections: ["Zeta"] } }),
    bot("general"),
  ];
  const lists = {};
  for (const [label, coordination] of [
    ["closed", { reach: "closed", enabled: false, mode: "all" }],
    ["chiefs", { reach: "chiefs", enabled: false, mode: "all" }],
    ["coordinator", { coordinator: true, enabled: false, mode: "all" }],
  ]) {
    const { node, rust } = await both(t, { bots, coordination }, async (rigged) => (await rigged.agent("/api/internal/agents")));
    assert.equal(node.status, 200, JSON.stringify(node));
    assert.deepEqual(rust, node, label);
    lists[label] = node.body.bots.map((one) => one.id);
  }
  assert.notDeepEqual(lists.closed, lists.chiefs);
  assert.notDeepEqual(lists.closed, lists.coordinator);
  assert.ok(!lists.closed.includes("elsewhere"));
});

test("an ended turn's token no longer lists bots like pinned Node", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const spec = { bots: [bot("asker"), bot("peer", { section: "Ops" })] };
  const { node, rust } = await both(t, spec, async (rigged) => {
    const before = await rigged.agent("/api/internal/agents");
    await rigged.end();
    return { before, after: await rigged.agent("/api/internal/agents"), hooksAfter: await rigged.agent("/api/internal/agents", rigged.hooks) };
  });
  assert.equal(node.before.status, 200);
  assert.equal(node.after.status, 401, JSON.stringify(node));
  assert.deepEqual(rust, node);
});

test("the list_bots tool answers like pinned Node's agents server", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const spec = {
    bots: [
      bot("asker", { section: "Ops" }),
      bot("peer", { section: "Ops", title: "Analyst", description: "x".repeat(300) }),
      bot("elsewhere", { section: "Zeta" }),
      bot("archived", { patch: { hidden: true } }),
    ],
  };
  const { node, rust } = await both(t, spec, async (rigged) => ({
    listed: await rigged.tools("list_bots"),
    forged: await rigged.tools("list_bots", {}, { token: "ab".repeat(32) }),
    hooks: await rigged.tools("list_bots", {}, { token: rigged.hooks.slice("Bearer ".length) }),
    ended: await (async () => { await rigged.end(); return rigged.tools("list_bots"); })(),
  }));
  assert.equal(node.listed.result.isError, false, JSON.stringify(node.listed));
  assert.match(node.listed.result.content[0].text, /- peer — Analyst/);
  assert.equal(node.forged.result.isError, true);
  assert.deepEqual(rust, node);
});

/** Saved-result ids and times as stable words, so two servers' answers compare. */
function tidy(value) {
  const seen = new Map();
  const text = JSON.stringify(value)
    .replace(/r-[0-9a-f-]{36}/g, (id) => `<saved ${seen.set(id, seen.get(id) ?? seen.size + 1).get(id)}>`)
    .replace(/"expiresAt":(\d+)/g, (_, at) => {
      assert.ok(Math.abs(Number(at) - (Date.now() + 3_600_000)) < 300_000, "expires in about an hour");
      return '"expiresAt":"in an hour"';
    });
  return JSON.parse(text);
}

const save = (rigged, text, extra = {}, token) => rigged.agent("/api/internal/tool-result", token, "POST", { text, ...extra });
const read = (rigged, id, offset, token) =>
  rigged.agent(`/api/internal/tool-result?id=${encodeURIComponent(id)}${offset === undefined ? "" : `&offset=${encodeURIComponent(offset)}`}`, token);
const savedId = (answer) => answer.body.id;

test("tool-result saves and pages a bounded text like pinned Node", {
  skip: process.platform === "win32", timeout: 180_000,
}, async (t) => {
  const spec = { bots: [bot("asker"), bot("peer")] };
  const { node, rust } = await both(t, spec, async (rigged) => {
    const out = {};
    const long = await save(rigged, "0123456789".repeat(4000));
    out.long = long;
    const id = savedId(long);
    out.pages = [];
    for (const offset of [undefined, "0", "16000", "32000", "40000", "40001", "-1", "1.5", "1e3", "0x10", " 7 ", "", "abc", "9007199254740992", "+5"]) {
      out.pages.push([offset, await read(rigged, id, offset)]);
    }
    const pair = savedId(await save(rigged, "a\u{1F600}b", { truncated: true }));
    out.pair = [await read(rigged, pair, 2), await read(rigged, pair, 1), await read(rigged, pair, 4), await read(rigged, pair, 5)];
    out.badIds = [];
    for (const bad of ["", "r-", id.toUpperCase(), id.slice(0, -1), `${id}0`, "r-zzzzzzzz-zzzz-zzzz-zzzz-zzzzzzzzzzzz"]) {
      out.badIds.push(await read(rigged, bad, "0"));
    }
    out.missingId = await rigged.agent("/api/internal/tool-result");
    out.unknown = await read(rigged, "r-00000000-0000-4000-8000-000000000000", "0");
    out.badBodies = [];
    for (const body of ["", "{}", "[]", "null", '{"text":""}', '{"text":5}', '{"text":"x","truncated":"yes"}', '{"text":"x","truncated":null}', JSON.stringify({ text: "x".repeat(131_073) })]) {
      out.badBodies.push(await rigged.agent("/api/internal/tool-result", undefined, "POST", body));
    }
    out.exact = await save(rigged, "x".repeat(131_072));
    out.claimed = [
      await save(rigged, "x", { botId: rigged.ids.peer.bot }),
      await save(rigged, "x", { fromBotId: rigged.ids.peer.bot }),
      await save(rigged, "x", { threadId: rigged.ids.peer.thread }),
      await save(rigged, "x", { fromThreadId: rigged.ids.peer.thread }),
      await rigged.agent(`/api/internal/tool-result?id=${id}&self=${rigged.ids.peer.bot}`),
    ];
    out.other = [
      await rigged.agent("/api/internal/tool-result", null, "POST", { text: "x" }),
      await rigged.agent("/api/internal/tool-result", `Bearer ${"cd".repeat(32)}`, "POST", { text: "x" }),
      await rigged.agent("/api/internal/tool-result", rigged.hooks, "POST", { text: "x" }),
      await read(rigged, id, "0", null),
      await read(rigged, id, "0", rigged.hooks),
    ];
    const peerToken = await rigged.turn("peer");
    out.peerReadsAskers = await read(rigged, id, "0", peerToken);
    const peerId = savedId(await save(rigged, "peer secret", {}, peerToken));
    out.askerReadsPeers = await read(rigged, peerId, "0");
    out.peerReadsOwn = await read(rigged, peerId, "0", peerToken);
    return tidy(out);
  });
  assert.equal(node.long.status, 201);
  assert.equal(node.long.body.length, 40_000);
  assert.equal(node.pair[0].body.offset, 1);
  assert.equal(node.askerReadsPeers.status, 404);
  assert.equal(node.exact.status, 201);
  assert.deepEqual(rust, node);
});

test("an ended turn's token can neither read nor save", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const { node, rust } = await both(t, { bots: [bot("asker")] }, async (rigged) => {
    const id = savedId(await save(rigged, "kept across turns"));
    await rigged.end();
    const out = {
      readAfter: await read(rigged, id, "0"),
      saveAfter: await save(rigged, "late"),
    };
    return tidy(out);
  });
  assert.equal(node.readAfter.status, 401);
  assert.equal(node.saveAfter.status, 401);
  assert.deepEqual(rust, node);
});

test("a bot keeps sixteen saved results and two mebibytes, the oldest going first", {
  skip: process.platform === "win32", timeout: 180_000,
}, async (t) => {
  const { node, rust } = await both(t, { bots: [bot("asker")] }, async (rigged) => {
    const out = { count: [], bytes: [] };
    const ids = [];
    for (let at = 0; at < 17; at += 1) ids.push(savedId(await save(rigged, `result ${at}`)));
    for (const id of [ids[0], ids[1], ids[16]]) out.count.push((await read(rigged, id, "0")).status);
    const wide = [];
    for (let at = 0; at < 9; at += 1) wide.push(savedId(await save(rigged, "\u00e9".repeat(131_072))));
    for (const id of [ids[16], wide[0], wide[1], wide[8]]) out.bytes.push((await read(rigged, id, "0")).status);
    return out;
  });
  assert.deepEqual(node.count, [404, 200, 200]);
  assert.deepEqual(node.bytes, [404, 404, 200, 200]);
  assert.deepEqual(rust, node);
});

const secrets = [
  "key sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789 end",
  "sk-proj-abcdefghijklmnopqrstuvwxyz",
  "token=ghp_abcdefghijklmnopqrstuvwxyz0123456789",
  "github_pat_11ABCDEFG0123456789_abcdefghijklmnop",
  "xoxb-" + "1234567890-abcdefghijklmnop",
  "AKIAABCDEFGHIJKLMNOP and ASIAABCDEFGHIJKLMNOP",
  "AIzaSyA-abcdefghijklmnopqrstuvwxyz012345",
  "ya29.a0AfH6SMBabcdefghijklmnop",
  "npm_abcdefghijklmnopqrstuvwxyz",
  "Authorization: Bearer abcdefghijklmnop1234",
  "Authorization: Basic dXNlcjpwYXNzd29yZA==",
  "password: hunter22hunter22",
  'api_key="abcdefgh12345678"',
  "MY_SERVICE_KEY=abc",
  "curl --token abcdef123456 https://x",
  "postgres://admin:s3cretpassw0rd@db.example.com/app",
  "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.abcdefghijklmno",
  "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASC\n-----END PRIVATE KEY-----",
  "-----BEGIN RSA PRIVATE KEY-----\nnever closed",
  "bak_abcdefghijklmnopqrstuvwxyz0123",
  "whsec_abcdefghijklmnopqrstuvwx",
  "SG.abcdefghijklmnopqrstuv.abcdefghijklmnopqrstuvwxyzabcdefghijklmnopq",
  "hf_abcdefghijklmnopqrstuvwxyz01234",
  "short",
  "a secret=🙂🙂🙂🙂🙂🙂🙂🙂 and nothing else",
  "plain prose with Basic configuration and a hotkey=ctrl",
];

test("a saved result is redacted as pinned Node redacts it, across a table of secrets", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const { node, rust } = await both(t, { bots: [bot("asker")] }, async (rigged) => {
    const out = [];
    for (const text of secrets) {
      const saved = await save(rigged, text);
      out.push([text, saved.status, (await read(rigged, savedId(saved), "0")).body.text]);
    }
    const crossing = "x_key=1 ".repeat(16_000);
    const edge = await save(rigged, crossing);
    out.push(["edge", edge.body.length, edge.body.truncated, (await read(rigged, savedId(edge), "131000")).body]);
    return tidy(out);
  });
  assert.ok(node.some(([, , text]) => typeof text === "string" && text.includes("redacted")), "Node redacts some of the table");
  assert.deepEqual(rust, node);
});

test("tool_result_read pages a saved result and a long list_bots saves its rest, like pinned Node", {
  skip: process.platform === "win32", timeout: 300_000,
}, async (t) => {
  const crowd = Array.from({ length: 140 }, (_, at) => bot(`crowd${at}`, { title: "Analyst", description: "d".repeat(150) }));
  const { node, rust } = await both(t, { bots: [bot("asker"), ...crowd] }, async (rigged) => {
    const out = {};
    const id = savedId(await save(rigged, "0123456789".repeat(4000)));
    out.read = [];
    for (const args of [{ id }, { id, offset: 16000 }, { id, offset: 40000 }, { id, offset: 40001 }, { id, offset: -1 }, { id, offset: 1.5 }, { id, offset: "5" }, { id, offset: null }, { id: 5 }, { id: "nope" }, {}]) {
      out.read.push([args, (await rigged.tools("tool_result_read", args)).result]);
    }
    out.forged = (await rigged.tools("tool_result_read", { id }, { token: "ab".repeat(32) })).result;
    const long = (await rigged.tools("list_bots")).result;
    out.long = long;
    const notice = long.content[0].text.match(/tool_result_read with id "(r-[0-9a-f-]{36})" and offset (\d+)/);
    assert.ok(notice, long.content[0].text.slice(-400));
    out.rest = (await rigged.tools("tool_result_read", { id: notice[1], offset: Number(notice[2]) })).result;
    return tidy(out);
  });
  assert.equal(node.long.isError, false);
  assert.match(node.long.content[0].text, /temporarily saved/);
  assert.deepEqual(rust, node);
});

const fenceRoutes = ["/api/internal/agents", "/api/internal/tool-result", "/api/internal/tool-result/", "/api/internal/tool-results", "/api/internal/hook",
  "/api/internal/hook/x", "/api/internal/HOOK", "/api/internal/data/mcp", "/api/internal/tool-timing", "/api/internal/threads", "/api/internal/session-search", "/api/internal/session-read", "/api/internal/rooms"];
const fenceMethods = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

test("the Bot API fence refuses the routes pinned Node's own fence module refuses", async () => {
  const { botApiRouteRefused, BOT_API_REFUSAL } = await importUpstream("server/bot-api-fence.ts");
  const table = fenceMethods.flatMap((method) => fenceRoutes.map((path) => ({ method, path, refused: botApiRouteRefused(method, path) })));
  const golden = JSON.parse(await readFile(fileURLToPath(new URL("../fixtures/bot-api-fence.json", import.meta.url)), "utf8"));
  assert.deepEqual(golden, { refusal: BOT_API_REFUSAL, table });
  assert.ok(table.some((row) => !row.refused) && table.some((row) => row.refused));
});


const A = 1_767_268_800_000;
const minute = 60_000;
const longText = `zebra ${"lorem ipsum ".repeat(900)}END`;
const sessionSpec = () => ({
  bots: [
    bot("asker", { patch: { memoryEnabled: false } }),
    bot("peer"),
    bot("memo"),
  ],
  tasks: [
    { key: "work", bot: "asker", title: "Pricing refactor" },
    { key: "old", bot: "asker", title: "Old audit", patch: { archivedAt: A + 90 * minute } },
    { key: "gone", bot: "asker", title: "Doomed" },
    { key: "api", bot: "asker", title: "From the API", raw: { botApi: true } },
    { key: "peerWork", bot: "peer", title: "Peer private" },
  ],
  rooms: [{ key: "team", name: "Pricing room", members: ["asker", "peer"] }],
  messages: [
    { thread: "asker", text: "Please audit the pricing page", at: A },
    { thread: "asker", role: "bot", text: "The pricing audit found three broken links on /plans", at: A + minute },
    { thread: "asker", text: "猫のabc 検索 テスト カタカナ", at: A + 2 * minute },
    { thread: "asker", role: "bot", text: "[Message from @peer, another bot in this OpenMausBot workspace] pricing numbers attached", at: A + 3 * minute },
    { thread: "asker", text: longText, at: A + 4 * minute },
    { thread: "asker", text: "tabs\tand\n\nnewlines  about   widgets", at: A + 5 * minute },
    { thread: "asker", text: "AND OR NOT NEAR * ^ : ( ) \"quoted\" - pricing", at: A + 6 * minute },
    { thread: "work", text: "refactor the pricing table in the task", at: A + 10 * minute },
    { thread: "old", text: "archived pricing audit notes", at: A + 20 * minute },
    { thread: "gone", text: "vanishedword was said here", at: A + 30 * minute },
    { thread: "api", text: "apiword said by an outside key", at: A + 40 * minute },
    { thread: "peer", text: "secretword in the peer's private conversation", at: A + 50 * minute },
    { thread: "peerWork", text: "secretword in the peer's task", at: A + 60 * minute },
    { thread: "team", text: "roomword pricing decided in the room", at: A + 70 * minute },
    { thread: "asker", text: "Zebra pricing again on the next day", at: A + 26 * 60 * minute },
  ],
  deleted: ["gone"],
});

/** Message ids as stable words, so two servers' answers compare. */
const idsAsWords = (value) => {
  const seen = new Map();
  return JSON.parse(JSON.stringify(value).replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, (id) => `<id ${seen.set(id, seen.get(id) ?? seen.size + 1).get(id)}>`));
};

const sessionRound = async (rigged) => {
  const call = (name, args) => rigged.tools(name, args);
  const calls = {
    plain: ["session_search", { query: "pricing" }],
    stopwords: ["session_search", { query: "the pricing of the audit" }],
    onlyStop: ["session_search", { query: "the of" }],
    phrase: ["session_search", { query: "broken links" }],
    miss: ["session_search", { query: "nonexistentword" }],
    cjk: ["session_search", { query: "猫" }],
    cjkMixed: ["session_search", { query: "猫のabc" }],
    kana: ["session_search", { query: "カタカナ" }],
    operators: ["session_search", { query: "AND OR NOT" }],
    star: ["session_search", { query: "*" }],
    quote: ["session_search", { query: "\"quoted\" -" }],
    paren: ["session_search", { query: "( ) : ^" }],
    near: ["session_search", { query: "NEAR/2 pricing" }],
    huge: ["session_search", { query: "pricing ".repeat(900) }],
    whitespace: ["session_search", { query: "tabs and widgets" }],
    peer: ["session_search", { query: "numbers attached" }],
    limit1: ["session_search", { query: "pricing", limit: 1 }],
    limit99: ["session_search", { query: "pricing", limit: 99 }],
    limitText: ["session_search", { query: "pricing", limit: 2.9 }],
    recent: ["session_search", { since: "9999d", until: "2026-06-30" }],
    recentWindow: ["session_search", { since: "2026-01-01", until: "2026-01-01" }],
    recentEpoch: ["session_search", { since: String(A + 5 * minute), until: String(A + 10 * minute) }],
    recentNone: ["session_search", { since: "1h", until: "2026-06-30" }],
    untilOnly: ["session_search", { query: "pricing", until: "2026-01-01" }],
    spanSince: ["session_search", { query: "pricing", since: "9999d" }],
    stamp: ["session_search", { query: "pricing", since: "2026-01-01T12:02:00Z", until: "2026-01-01T12:06:30.500Z" }],
    badSince: ["session_search", { query: "pricing", since: "next week" }],
    noQuery: ["session_search", {}],
    blanks: ["session_search", { query: "  ", since: "", scope: null }],
    archived: ["session_search", { query: "archived" }],
    deleted: ["session_search", { query: "vanishedword" }],
    botApi: ["session_search", { query: "apiword" }],
    otherBot: ["session_search", { query: "secretword" }],
    room: ["session_search", { query: "roomword" }],
    scopeConversations: ["session_search", { query: "pricing", scope: "conversations" }],
    scopeAll: ["session_search", { query: "pricing", scope: "all" }],
    scopeBad: ["session_search", { query: "pricing", scope: "nowhere" }],
  };
  const out = {};
  for (const [key, [name, args]] of Object.entries(calls)) out[key] = await call(name, args);
  return idsAsWords(out);
};

test("session_search answers like pinned Node's agents server over a Node-written history", {
  skip: process.platform === "win32", timeout: 300_000,
}, async (t) => {
  const { node, rust } = await both(t, sessionSpec(), sessionRound);
  assert.equal(node.plain.result.isError, false, JSON.stringify(node.plain));
  assert.match(node.plain.result.content[0].text, /pricing/);
  assert.match(node.room.result.content[0].text, /room "Pricing room"/);
  assert.match(node.otherBot.result.content[0].text, /^Nothing of yours/);
  for (const key of Object.keys(node)) assert.deepEqual(rust[key], node[key], key);
});

const hitsFor = async (rigged, query) => (await rigged.agent(`/api/internal/session-search?fromBotId=${rigged.ids.asker.bot}&q=${encodeURIComponent(query)}&scope=conversations`)).body.hits;
const rawThread = (rigged, name) => rigged.ids[name.replace(/:thread$/, "")].thread;

const readRound = async (rigged) => {
  const out = {};
  const messages = {};
  for (const [key, query] of Object.entries({ first: "audit", long: "lorem", cjk: "猫", peer: "numbers", work: "refactor", archived: "archived", room: "roomword" })) {
    const hit = (await hitsFor(rigged, query))[0];
    messages[key] = { thread_id: rawThread(rigged, hit.threadId), message_id: hit.messageId };
  }
  for (const [key, args] of Object.entries(messages)) out[key] = await rigged.tools("session_read", args);
  out.viaSearch = await rigged.tools("session_search", messages.first);
  out.missing = await rigged.tools("session_read", { thread_id: messages.first.thread_id, message_id: "no-such" });
  out.noMessage = await rigged.tools("session_read", { thread_id: messages.first.thread_id });
  out.blankThread = await rigged.tools("session_read", { thread_id: " ", message_id: messages.first.message_id });
  out.otherBotThread = await rigged.tools("session_read", { thread_id: rigged.ids.peer.thread, message_id: messages.first.message_id });
  out.peerPrivate = await (async () => {
    const hit = (await rigged.agent(`/api/internal/session-search?fromBotId=${rigged.ids.peer.bot}&q=secretword`)).status;
    return hit;
  })();
  out.route = {
    both: await rigged.agent(`/api/internal/session-read?fromBotId=${rigged.ids.asker.bot}&threadId=${messages.first.thread_id}&messageId=${messages.first.message_id}`),
    none: await rigged.agent(`/api/internal/session-read?fromBotId=${rigged.ids.asker.bot}`),
    notBot: await rigged.agent("/api/internal/session-read?fromBotId=nobody&threadId=a&messageId=b"),
    noToken: await rigged.agent("/api/internal/session-read", null),
    hooks: await rigged.agent("/api/internal/session-read", rigged.hooks),
    searchBad: await rigged.agent(`/api/internal/session-search?fromBotId=${rigged.ids.asker.bot}`),
    searchLimit: await rigged.agent(`/api/internal/session-search?fromBotId=${rigged.ids.asker.bot}&q=pricing&limit=abc`),
    searchHooks: await rigged.agent("/api/internal/session-search?q=x", rigged.hooks),
  };
  for (const { body } of Object.values(out.route)) {
    for (const row of [body, ...(body?.hits ?? [])]) if (row?.threadId === "asker:thread") delete row.task;
  }
  await rigged.end();
  out.ended = await rigged.tools("session_search", { query: "pricing" });
  out.endedRoute = await rigged.agent(`/api/internal/session-search?fromBotId=${rigged.ids.asker.bot}&q=pricing`);
  out.forged = await rigged.tools("session_read", messages.first, { token: "ab".repeat(32) });
  return idsAsWords(out);
};

test("session_read answers like pinned Node, and another bot's conversation stays unread", {
  skip: process.platform === "win32", timeout: 300_000,
}, async (t) => {
  const { node, rust } = await both(t, sessionSpec(), readRound);
  assert.equal(node.first.result.isError, false, JSON.stringify(node.first));
  assert.match(node.long.result.content[0].text, /…\n/);
  assert.equal(node.otherBotThread.result.isError, true);
  assert.equal(node.ended.result.isError, true);
  for (const key of Object.keys(node)) assert.deepEqual(rust[key], node[key], key);
});

test("what this backend does not hold is refused in words, never answered short", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const rigged = await rig(t, "rust", sessionSpec());
  for (const scope of ["memory", "team", "threads"]) {
    const refused = await rigged.tools("session_search", { query: "pricing", scope });
    assert.equal(refused.result.isError, true, scope);
    assert.match(refused.result.content[0].text, /not ported to the Rust backend/, scope);
  }
  for (const since of ["last 2 tuesdays", "2026-01-01 10:00", "Jan 1 2026"]) {
    const refused = await rigged.tools("session_search", { query: "pricing", since });
    assert.equal(refused.result.isError, true, since);
    assert.match(refused.result.content[0].text, /not ported to the Rust backend/, since);
  }
  const nul = await rigged.tools("session_search", { query: "pricing\u0000audit" });
  assert.equal(nul.result.isError, true);
  assert.match(nul.result.content[0].text, /NUL/);
  const on = await rig(t, "rust", { ...sessionSpec(), bots: [bot("asker"), bot("peer"), bot("memo")] });
  const all = await on.tools("session_search", { query: "pricing" });
  assert.equal(all.result.isError, true);
  assert.match(all.result.content[0].text, /not ported to the Rust backend/);
  const mine = await on.tools("session_search", { query: "pricing", scope: "conversations" });
  assert.equal(mine.result.isError, false, JSON.stringify(mine));
});

const recallNode = fileURLToPath(new URL("../fixtures/recall-node.mjs", import.meta.url));

test("rows Rust writes are searchable by pinned Node's recall exactly as by Rust's own tool", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const rigged = await rig(t, "rust", { bots: [bot("asker", { patch: { memoryEnabled: false } })] });
  const texts = ["Pricing 猫のabc 検索 notes", "quote \"marks\" and AND OR *", "tabs\tand\n\nlines of pricing", "カタカナ and ひらがな plus 漢字text"];
  for (const text of texts) {
    const sent = await call(rigged.server, "POST", `/api/bots/${rigged.ids.asker.bot}/messages`, { threadId: rigged.ids.asker.thread, text, sendId: randomUUID() });
    assert.ok([200, 202].includes(sent.status), JSON.stringify(sent.body));
  }
  await rigged.end();
  const token = await rigged.turn("asker");
  const queries = ["pricing", "猫", "猫のabc", "marks", "AND OR", "カタカナ", "ひらがな", "漢字", "漢字text", "lines", "list team", "nothing-here"];
  const copy = join(tmpdir(), `omb-recall-${randomUUID()}`);
  t.after(() => rm(copy, { recursive: true, force: true }));
  await run("/bin/cp", ["-R", rigged.dir, copy]);
  const node = JSON.parse((await run(process.execPath, [recallNode, copy, JSON.stringify({ threads: [rigged.ids.asker.thread], queries })], {
    env: { HOME: copy, OMB_DATA_DIR: copy, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 30_000,
  })).stdout.trim().split("\n").at(-1));
  let found = 0;
  for (const query of queries) {
    const answer = await rigged.agent(`/api/internal/session-search?fromBotId=${rigged.ids.asker.bot}&q=${encodeURIComponent(query)}&limit=25&scope=conversations`, token);
    assert.equal(answer.status, 200, JSON.stringify(answer));
    const mine = answer.body.hits
      .map(({ threadId, messageId, at, role, snippet, from, peer }) => ({ threadId: rigged.ids.asker.thread, messageId, at, role, snippet, ...(from ? { from } : {}), ...(peer ? { peer } : {}) }));
    assert.deepEqual(mine, node.hits[query], query);
    found += mine.length;
  }
  assert.ok(found >= texts.length, "Rust's own rows are found");
});

const roomsSpec = (extra = {}) => ({
  bots: [bot("asker"), bot("peer"), bot("memo", { patch: { hidden: true } })],
  rooms: [
    { key: "team", name: "Pricing room", members: ["asker", "peer", "memo"] },
    { key: "other", name: "Not yours", members: ["peer", "memo"] },
    { key: "pending", name: "Unfinished", members: ["asker", "peer"], setup: { completed: false } },
    { key: "said", name: "Unfinished but said", members: ["asker"], setup: { completed: false } },
    { key: "dm", name: "Pair", members: ["asker", "peer"], dm: true },
  ],
  messages: [{ thread: "said", text: "hello room" }, { thread: "team", text: "kickoff" }],
  ...extra,
});

const roomsRound = async (rigged) => {
  const out = {
    tool: await rigged.tools("list_rooms"),
    forged: await rigged.tools("list_rooms", {}, { token: "ab".repeat(32) }),
    route: await rigged.agent(`/api/internal/rooms?fromBotId=${rigged.ids.asker.bot}`),
    otherSender: await rigged.agent(`/api/internal/rooms?fromBotId=${rigged.ids.peer.bot}`),
    noToken: await rigged.agent("/api/internal/rooms", null),
    hooks: await rigged.agent("/api/internal/rooms", rigged.hooks),
  };
  await rigged.end();
  out.ended = await rigged.tools("list_rooms");
  out.endedRoute = await rigged.agent("/api/internal/rooms");
  return idsAsWords(out);
};

test("list_rooms answers like pinned Node: member rooms, unfinished rooms and no one-to-one channels", {
  skip: process.platform === "win32", timeout: 200_000,
}, async (t) => {
  const { node, rust } = await both(t, roomsSpec(), roomsRound);
  const text = node.tool.result.content[0].text;
  assert.match(text, /Pricing room \[id: <id \d+>\] — members: asker, peer, memo/);
  assert.match(text, /Unfinished but said/);
  assert.match(text, /Unfinished: that room is still being set up/);
  assert.doesNotMatch(text, /Not yours|Pair/);
  for (const key of Object.keys(node)) assert.deepEqual(rust[key], node[key], key);
});

test("list_rooms lists fifty rooms at most, like pinned Node", {
  skip: process.platform === "win32", timeout: 200_000,
}, async (t) => {
  const crowd = Array.from({ length: 55 }, (_, at) => ({ key: `r${at}`, name: `Room ${at}`, members: ["asker"] }));
  const { node, rust } = await both(t, roomsSpec({ rooms: crowd, messages: [] }), async (rigged) => idsAsWords({ tool: await rigged.tools("list_rooms") }));
  assert.equal(node.tool.result.content[0].text.split("\n").filter((line) => line.startsWith("- Room ")).length, 50);
  assert.deepEqual(rust, node);
});

test("list_rooms and list_bots refuse in words when the person's other places are noted, which Rust does not read", {
  skip: process.platform === "win32", timeout: 200_000,
}, async (t) => {
  const places = { v: 1, at: 1, self: { name: "Laptop", kind: "computer" }, places: [{ name: "Cloud", kind: "cloud", bots: ["x"] }] };
  const { node, rust } = await both(t, roomsSpec({ places }), async (rigged) => ({ tool: await rigged.tools("list_rooms"), bots: await rigged.tools("list_bots") }));
  assert.match(node.tool.result.content[0].text, /Rooms on another of the person's places/);
  assert.equal(rust.tool.result.isError, true);
  assert.match(rust.tool.result.content[0].text, /not ported to the Rust backend/);
  assert.match(node.bots.result.content[0].text, /The person's bots in their other places/);
  assert.equal(rust.bots.result.isError, true);
  assert.match(rust.bots.result.content[0].text, /the bots of the person's other places/);
});

const damageIndex = (directory, statement) => run(process.execPath, ["-e", `
  const { DatabaseSync } = require("node:sqlite");
  const db = new DatabaseSync(process.argv[1] + "/messages.db", { defensive: false });
  db.exec(process.argv[2]);
  db.close();
`, directory, statement], { timeout: 20_000 });

test("a missing or damaged search index answers 503 in words, never an empty list", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const rigged = await rig(t, "rust", sessionSpec());
  const search = (query) => rigged.agent(`/api/internal/session-search?fromBotId=${rigged.ids.asker.bot}&q=${query}&scope=conversations`);
  assert.equal((await search("pricing")).status, 200);
  await damageIndex(rigged.dir, "UPDATE messages_fts_data SET block = x'0000' WHERE id > 10");
  const damaged = await search("pricing");
  assert.equal(damaged.status, 503, JSON.stringify(damaged));
  assert.match(damaged.body.error, /search index is missing or damaged/);
  const tool = await rigged.tools("session_search", { query: "pricing", scope: "conversations" });
  assert.equal(tool.result.isError, true);
  assert.match(tool.result.content[0].text, /search index is missing or damaged/);
  await damageIndex(rigged.dir, "DROP TRIGGER IF EXISTS messages_fts_ai; DROP TRIGGER IF EXISTS messages_fts_ad; DROP TRIGGER IF EXISTS messages_fts_au; DROP TABLE messages_fts");
  const missing = await search("pricing");
  assert.equal(missing.status, 503, JSON.stringify(missing));
  assert.match(missing.body.error, /search index is missing or damaged/);
  const recent = await rigged.agent(`/api/internal/session-search?fromBotId=${rigged.ids.asker.bot}&since=9999d&scope=conversations`);
  assert.equal(recent.status, 200, "listing without a query does not need the index");
});

test("rows after an edit, a branch switch, a deleted bot and a later turn stay in step with the index", {
  skip: process.platform === "win32", timeout: 180_000,
}, async (t) => {
  const rigged = await rig(t, "rust", {
    bots: [bot("asker", { patch: { memoryEnabled: false } }), bot("gone")],
    messages: [{ thread: "gone", text: "echo vanishing wording" }],
  });
  const { bot: botId, thread } = rigged.ids.asker;
  const send = (threadId, text) => call(rigged.server, "POST", `/api/bots/${botId}/messages`, { threadId, text, sendId: randomUUID() });
  const first = await send(thread, "alpha original wording 猫のabc");
  assert.ok([200, 202].includes(first.status), JSON.stringify(first.body));
  await rigged.end();
  const history = async (threadId) => (await call(rigged.server, "GET", `/api/threads/${threadId}/messages?limit=50`)).body?.messages ?? [];
  const source = (await history(thread)).find((row) => row.role === "user" && row.text.includes("alpha"));
  assert.ok(source, "the first message was written");
  const edited = await rigged.after(() => call(rigged.server, "POST", `/api/bots/${botId}/messages/${source.id}/edit`, { threadId: thread, text: "charlie edited wording カタカナ", sendId: randomUUID() }));
  await rigged.done(thread);
  let switched;
  await waitFor(async () => {
    switched = await call(rigged.server, "POST", `/api/bots/${botId}/active-branch`, { threadId: thread, messageId: source.id });
    return switched.status !== 409;
  }, 15_000);
  assert.equal(switched.status, 200, JSON.stringify(switched.body));
  const removed = await call(rigged.server, "DELETE", `/api/bots/${rigged.ids.gone.bot}`);
  assert.ok([200, 204].includes(removed.status), JSON.stringify(removed));
  const token = await rigged.after(() => send(thread, "delta last wording"));
  const queries = ["alpha", "charlie", "delta", "original", "edited", "echo", "vanishing", "猫", "カタカナ"];
  const copy = join(tmpdir(), `omb-recall-${randomUUID()}`);
  t.after(() => rm(copy, { recursive: true, force: true }));
  await run("/bin/cp", ["-R", rigged.dir, copy]);
  const node = JSON.parse((await run(process.execPath, [recallNode, copy, JSON.stringify({ threads: [thread, rigged.ids.gone.thread], queries })], {
    env: { HOME: copy, OMB_DATA_DIR: copy, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 30_000,
  })).stdout.trim().split("\n").at(-1));
  assert.notEqual(edited, undefined);
  let found = 0;
  for (const query of queries) {
    const answer = await rigged.agent(`/api/internal/session-search?fromBotId=${botId}&q=${encodeURIComponent(query)}&limit=25&scope=conversations`, token);
    assert.equal(answer.status, 200, JSON.stringify(answer));
    const mine = answer.body.hits.map((hit) => hit.messageId).sort();
    assert.deepEqual(mine, node.hits[query].map((hit) => hit.messageId).sort(), `Node's recall: ${query}`);
    assert.deepEqual(mine, node.expected[query].sort(), `rows that hold the word: ${query}`);
    found += mine.length;
  }
  assert.ok(found >= 5, "the written rows are found");
});
