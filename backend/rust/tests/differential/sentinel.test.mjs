import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { appendFileSync, cpSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { upstreamPath } from "../../../../verification/upstream-source.mjs";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const nodeMain = "const { main } = await import(process.argv[1]); process.exitCode = await main(['sentinel', ...process.argv.slice(2)]);";
const HOUR = 3_600_000;

function run(command, args, env) {
  return new Promise((resolve) => {
    execFile(command, args, { env, timeout: 60_000 }, (error, stdout, stderr) => {
      resolve({ code: error ? error.code : 0, stdout, stderr });
    });
  });
}

function sides(root) {
  const env = { PATH: process.env.PATH, HOME: join(root, "home"), OMB_DATA_DIR: join(root, "unused") };
  mkdirSync(env.HOME, { recursive: true });
  return {
    node: (...args) => run(process.execPath, ["--input-type=module", "-e", nodeMain, upstreamPath("server/cli.ts"), ...args], env),
    rust: (...args) => run(binary, ["sentinel", ...args], env),
  };
}

function place(t) {
  const root = mkdtempSync(join(tmpdir(), "omb-sentinel-"));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const data = join(root, "data");
  mkdirSync(join(data, "events"), { recursive: true });
  writeFileSync(join(data, "bots.json"), JSON.stringify([
    { id: "b1", name: "Editor", threadId: "t1", tasks: [{ threadId: "t2" }] },
    { id: "b2", name: "Editor 10", threadId: "t3", tasks: [] },
  ]));
  // the app keeps its databases open in WAL mode; recent rows are only in the -wal file
  const messages = new DatabaseSync(join(data, "messages.db"));
  messages.exec("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; CREATE TABLE messages (thread_id TEXT, id TEXT, at INTEGER, kind TEXT, json TEXT); CREATE INDEX messages_thread_at ON messages(thread_id, at);");
  const runtime = new DatabaseSync(join(data, "runtime.db"));
  runtime.exec("CREATE TABLE assignments (id TEXT, status TEXT, assignee_bot_id TEXT, assignee_thread_id TEXT); CREATE TABLE assignment_events (id INTEGER PRIMARY KEY, assignment_id TEXT, at INTEGER, kind TEXT);");
  t.after(() => { messages.close(); runtime.close(); });
  const base = Date.now() - 6 * HOUR;
  return {
    root, data, base,
    tool(id, at, thread, json) {
      messages.prepare("INSERT INTO messages VALUES (?, ?, ?, 'activity', ?)").run(thread, id, at, JSON.stringify(json));
    },
    turn(thread, event) {
      appendFileSync(join(data, "events", `${thread}.ndjson`), `${JSON.stringify({ type: "turn.completed", ...event })}\n`);
    },
    wait(id, status, events) {
      runtime.prepare("INSERT INTO assignments VALUES (?, ?, '', 't3')").run(id, status);
      for (const [at, kind] of events) runtime.prepare("INSERT INTO assignment_events (assignment_id, at, kind) VALUES (?, ?, ?)").run(id, at, kind);
    },
  };
}

function seed(p) {
  const shell = (n) => ({ turnId: "u1", tool: { name: "Bash", ok: false, output: `Exit code 127\n/Users/ann/x${n}.sh: command not found` } });
  for (const n of [1, 2, 3]) p.tool(`m${n}`, p.base + n, "t1", shell(n));
  p.tool("m4", p.base + 10, "t2", { turnId: "u2", from: { botId: "b9" }, tool: { name: "mcp__github__get_issue", ok: false, output: "Issue \"Acme\" 550e8400-e29b-41d4-a716-446655440000 at https://x.y/z not found for ann@example.com (12.5 s)" } });
  p.tool("m5", p.base + 11, "t3", { tool: { name: "Editor 10's room turn made no progress for 3 minutes and was stopped", ok: false } });
  p.tool("m6", p.base + 12, "t3", { tool: { name: "Editor is held (stopped by you) — @mention it or say resume", ok: false } });
  p.tool("m7", p.base + 13, "t1", { turnId: "u3", tool: { name: "mcp__computer__click", ok: false, summary: "Element bx_9f2c1 tu-123-4 deadbeefcafe gone" } });
  p.tool("m8", p.base + 14, "t1", { turnId: "u3", tool: { name: "Read", ok: true, output: "fine" } });
  p.tool("m9", p.base + 15, "t1", "not json");
  const at = (offset) => new Date(p.base + offset).toISOString();
  p.turn("t2", { eventId: "e1", turnId: "u2", createdAt: at(20), ok: false, stopReason: "timed_out", cost: 0.5 });
  p.turn("t2", { eventId: "e2", turnId: "u4", createdAt: at(21), ok: true, stopReason: "max_turns", cost: 7.25 });
  p.turn("t2", { eventId: "e3", createdAt: at(22), ok: false, stopReason: "interrupted" });
  p.turn("t1", { eventId: "e4", createdAt: at(23), ok: false, stopReason: "quota", cost: null });
  p.turn("t1", { eventId: "e5", createdAt: "not a time", ok: false });
  appendFileSync(join(p.data, "events", "t1.ndjson"), "{\"type\":\"turn.completed\",\"eventId\":\"half");
  p.wait("a1", "done", [[p.base + 30, "enqueued"], [p.base + 30 + 400_000, "started"]]);
  p.wait("a2", "done", [[p.base + 40, "enqueued"], [p.base + 41, "started"]]);
}

/** What may differ between two runs a few milliseconds apart: the clock and the folder each side writes to. */
function comparable(text, out) {
  return text.split(out).join("<out>").replace(/"(at|lastScanAt)":\d+/g, "\"$1\":<now>");
}

/** Every file the fingerprint reads, so a change between the two runs is reported as that and not as a difference. */
function sourceStats(data) {
  const names = [...readdirSync(data), ...readdirSync(join(data, "events")).map((name) => join("events", name))];
  return names.sort().map((name) => { const st = statSync(join(data, name)); return `${name}:${st.ino}:${st.size}:${st.mtimeMs}`; });
}

async function both(p, args, outs) {
  const s = sides(p.root);
  const stats = sourceStats(p.data);
  const node = await s.node(...args(outs.node));
  const rust = await s.rust(...args(outs.rust));
  assert.deepEqual(sourceStats(p.data), stats, "the data dir changed while the two sides scanned it");
  const files = (out) => {
    const read = (name) => { try { return readFileSync(join(out, name), "utf8"); } catch { return null; } };
    return { issues: read("issues.jsonl"), state: read("state.json") };
  };
  const shown = (result, out) => ({ code: result.code, stdout: comparable(result.stdout, out), stderr: comparable(result.stderr, out), ...Object.fromEntries(Object.entries(files(out)).map(([k, v]) => [k, v === null ? null : comparable(v, out)])) });
  const expected = shown(node, outs.node);
  assert.deepEqual(shown(rust, outs.rust), expected);
  return { node, rust, expected };
}

const outsOf = (p, name) => ({ node: join(p.root, `${name}-node`), rust: join(p.root, `${name}-rust`) });
const scanArgs = (p, ...more) => (out) => ["--data-dir", p.data, "--out", out, ...more];

test("sentinel scans, rescans and continues after new records like pinned Node", async (t) => {
  const p = place(t);
  seed(p);
  const outs = outsOf(p, "out");
  const first = await both(p, scanArgs(p, "--json"), outs);
  const summary = JSON.parse(first.node.stdout);
  assert.equal(summary.scanned, true);
  assert.ok(summary.added >= 6, first.node.stdout);
  assert.doesNotMatch(first.expected.issues, /ann|Acme|example\.com|command not found\\n/);
  assert.match(first.expected.issues, /"queue_wait"/);
  // unchanged sources: nothing to read
  const idle = await both(p, scanArgs(p), outs);
  assert.match(idle.node.stdout, /nothing changed since the last scan/);
  // a later turn, a tool that failed again, and the rest of the half-written line
  appendFileSync(join(p.data, "events", "t1.ndjson"), `",${JSON.stringify({ createdAt: new Date(p.base + 50).toISOString(), ok: false, stopReason: "auth_required" }).slice(1)}\n`);
  p.tool("m10", p.base + 60, "t1", { turnId: "u1", tool: { name: "Bash", ok: false, output: "Exit code 127\nfoo: command not found" } });
  const later = await both(p, scanArgs(p), outs);
  assert.match(later.node.stdout, /new occurrences/);
});

test("sentinel in Rust continues from pinned Node's files, and Node from Rust's, after a restart", async (t) => {
  const p = place(t);
  seed(p);
  const s = sides(p.root);
  const nodeOut = join(p.root, "node-first");
  const rustOut = join(p.root, "rust-first");
  assert.equal((await s.node(...scanArgs(p)(nodeOut))).code, 0);
  assert.equal((await s.rust(...scanArgs(p)(rustOut))).code, 0);
  p.tool("m11", p.base + 70, "t2", { turnId: "u5", tool: { name: "exec_command", ok: false, output: "permission denied, exit 1" } });
  p.turn("t2", { eventId: "e6", createdAt: new Date(p.base + 71).toISOString(), ok: false, stopReason: "error", cost: 11 });
  const outs = { node: join(p.root, "swap-node"), rust: join(p.root, "swap-rust") };
  cpSync(rustOut, outs.node, { recursive: true });
  cpSync(nodeOut, outs.rust, { recursive: true });
  await both(p, scanArgs(p, "--json"), outs);
});

test("sentinel after a scan killed between its two writes, or with damaged files, matches pinned Node", async (t) => {
  const p = place(t);
  seed(p);
  const s = sides(p.root);
  const before = join(p.root, "before");
  assert.equal((await s.node(...scanArgs(p)(before))).code, 0);
  const stateBefore = readFileSync(join(before, "state.json"), "utf8");
  p.tool("m12", p.base + 80, "t1", { turnId: "u6", tool: { name: "mcp__browser__open", ok: false, output: "timed out after 30 s" } });
  const after = join(p.root, "after");
  cpSync(before, after, { recursive: true });
  assert.equal((await s.node(...scanArgs(p)(after))).code, 0);
  // kill -9 after issues.jsonl was replaced and before state.json was: new issues beside the old state
  const crashed = outsOf(p, "crashed");
  for (const out of Object.values(crashed)) {
    mkdirSync(out);
    writeFileSync(join(out, "issues.jsonl"), readFileSync(join(after, "issues.jsonl")));
    writeFileSync(join(out, "state.json"), stateBefore);
  }
  await both(p, scanArgs(p, "--json"), crashed);
  // a state from another version, damaged fields, and a damaged issue line
  for (const [name, state] of [["version", "{\"version\":1}"], ["logs", "{\"version\":2,\"logs\":[],\"seen\":{}}"], ["fingerprint", "{\"version\":2,\"logs\":{},\"seen\":{},\"fingerprint\":5,\"lastScanAt\":1}"], ["extra", "{\"version\":2,\"logs\":{},\"seen\":{},\"lastScanAt\":null,\"kept\":true}"]]) {
    const outs = outsOf(p, `damaged-${name}`);
    for (const out of Object.values(outs)) {
      mkdirSync(out);
      writeFileSync(join(out, "state.json"), state);
      writeFileSync(join(out, "issues.jsonl"), `not json\n${readFileSync(join(before, "issues.jsonl"), "utf8").split("\n")[0]}\n\n`);
    }
    await both(p, scanArgs(p), outs);
  }
});

test("sentinel refuses arguments and places like pinned Node", async (t) => {
  const p = place(t);
  const repo = join(p.root, "repo");
  mkdirSync(join(repo, ".git"), { recursive: true });
  const cases = [
    ["--help"],
    ["--data-dir"],
    ["--out", "--json"],
    ["--json", "--cost", "-1"],
    ["--queue-wait", ""],
    ["--queue-wait", "abc", "--json"],
    ["--bogus"],
    ["--data-dir", join(p.root, "missing"), "--json"],
    ["--data-dir", p.data, "--out", join(p.data, "issues")],
    ["--data-dir", p.data, "--out", join(repo, "deep", "issues"), "--json"],
    ["--data-dir", p.data, "--out", "<OUT>", "--queue-wait", "0x10", "--cost", " 2.5 ", "--once"],
  ];
  for (const args of cases) {
    const s = sides(p.root);
    const out = (side) => join(p.root, `ok-${side}`);
    const fill = (side) => args.map((arg) => (arg === "<OUT>" ? out(side) : arg));
    const [node, rust] = [await s.node(...fill("node")), await s.rust(...fill("rust"))];
    const shown = (r, side) => ({ code: r.code, stdout: comparable(r.stdout, out(side)), stderr: r.stderr });
    assert.deepEqual(shown(rust, "rust"), shown(node, "node"), args.join(" "));
  }
  // the default --out: under the home, one folder per data dir, never the data dir itself
  const s = sides(p.root);
  const [node, rust] = [await s.node("--data-dir", p.data, "--json"), await s.rust("--data-dir", p.data, "--json")];
  assert.equal(JSON.parse(rust.stdout).out, JSON.parse(node.stdout).out);
});
