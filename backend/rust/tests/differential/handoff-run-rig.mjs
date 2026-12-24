// Places for the hand-off tests: a pinned Node server or the Rust binary over a seeded workspace, each with the same fake
// engine, and the calls a place that asks makes of one that answers.
import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { copyFileSync, existsSync } from "node:fs";
import { mkdir, mkdtemp, open, readFile, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { copyVerificationWorkspace, launchVerificationServer, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

export { waitFor };
export const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
export const ownerHeader = "x-openmausbot-desktop-owner";
const run = promisify(execFile);
const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";

export const LAPTOP = { id: "computer-laptop", name: "Laptop" };
export const BOT_NAMES = ["walk", "cloud", "returning", "live", "arrive", "stay", "place", "busy", "lapse", "lapse2", "cross", "frame", "shape", "release", "full-bot"];

export async function request(origin, path, options = {}) {
  const response = await fetch(origin + path, { ...options, signal: AbortSignal.timeout(20_000) });
  const body = await response.text();
  let parsed = body;
  try { parsed = body ? JSON.parse(body) : null; } catch { /* a body that is not JSON compares as text */ }
  return { status: response.status, body: parsed };
}

const seedModule = (format, names, patches = {}) => `
  import { acquireDataDirLease } from ${JSON.stringify(upstreamPath("server/data-dir-lease.ts"))};
  import { Store } from ${JSON.stringify(upstreamPath("server/store.ts"))};
  import { closeThreadRows } from ${JSON.stringify(upstreamPath("server/registry-dual.ts"))};
  import { closeMessageDb } from ${JSON.stringify(upstreamPath("server/message-db.ts"))};
  import { flushLaterSaves } from ${JSON.stringify(upstreamPath("server/save-batch.ts"))};
  const directory = process.env.OMB_DATA_DIR;
  const lease = acquireDataDirLease(directory);
  const store = new Store(() => ({ instanceId: "claude", model: "claude-sonnet-5" }));
  const starter = store.bots[0].id;
  const bots = {};
  for (const name of ${JSON.stringify(names)}) bots[name] = store.createBot({ name }, { seedMessages: false, settle: (bot) => { if (name !== "full-bot") store.patchBot(bot.id, { approvalMode: "ask", autoApprove: false }); if (${JSON.stringify(patches)}[name]) store.patchBot(bot.id, ${JSON.stringify(patches)}[name]); } }).id;
  flushLaterSaves();
  closeThreadRows();
  closeMessageDb();
  lease.release();
  console.log(JSON.stringify({ starter, bots, threads: Object.fromEntries(Object.entries(bots).map(([name, id]) => [name, store.bot(id).threadId])), format: ${format} }));
`;

export function seedFixture(root, format, names = BOT_NAMES, patches = {}) {
  const env = { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH };
  return run(process.execPath, [
    upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root,
    format === 2 ? "seed-conversation-writes-inline" : "seed-conversation-writes", randomUUID(),
  ], { env, timeout: 30_000 }).then(() => run(process.execPath, ["--input-type=module", "--eval", seedModule(format, names, patches)], { env, timeout: 30_000 }))
    .then(({ stdout }) => JSON.parse(stdout.trim().split("\n").at(-1)));
}

/** The engine both sides run: the repository's fake, answering `reply`, held at `hold` (a file that is made to let it end).
 * `apart`: the id of a bot (or a function of the seeded fixture returning it) whose held calls end by `place.releaseApart()` and not by `releaseCalls()`.
 * `failure`: true fails every turn; a string (or a function of the seeded fixture that returns one) fails the first turn whose working folder holds it, and no other. */
async function engine(root, { reply, hold, failure, start, calls, capture, release, apart }) {
  const cli = join(root, "claude-fake");
  const executable = [process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(quote).join(" ");
  await writeFile(cli, [
    "#!/bin/sh",
    ...(capture ? [`printf '%s\\0' "$@" > "${root}/argv-$$.log"`] : []),
    ...(start ? [start.turnsOnly ? 'case "$*" in *--mcp-config*)' : 'case "$*" in *--version*) ;; *)', `  : > ${quote(start.started)}`, `  read _ < ${quote(start.gate)} ;;`, ...(start.turnsOnly ? ["*) ;;"] : []), "esac"] : []),
    ...(release ? [`export FAKE_CLAUDE_RELEASE=${quote(release)}`] : []),
    ...(apart ? [`case "$PWD" in *${apart}*) export FAKE_CLAUDE_RELEASE=${quote(join(root, "release-apart"))} ;; esac`] : []),
    ...(calls ? [`export FAKE_CLAUDE_TOOL_CALLS_FILE=${quote(calls)}`] : ["export FAKE_CLAUDE_TOOL_CALLS='[]'"]), "export FAKE_CLAUDE_VERSION=2.1.284",
    `export FAKE_CLAUDE_PROMPTS=${quote(join(root, "prompts.jsonl"))}`,
    `export FAKE_CLAUDE_REPLIES=${quote(JSON.stringify([reply, reply, reply, reply]))}`,
    ...(hold ? ["export FAKE_CLAUDE_MODE=slow", `export FAKE_CLAUDE_SLOW_FINISH_GATE=${quote(hold)}`] : []),
    ...(failure === true ? ["export FAKE_CLAUDE_MODE=error-result"] : []),
    ...(typeof failure === "string" ? ['case "$*" in *--mcp-config*)', `  case "$PWD" in *${failure}*) [ -e ${quote(join(root, "failed"))} ] || { : > ${quote(join(root, "failed"))}; export FAKE_CLAUDE_MODE=error-result; } ;; esac ;;`, "esac"] : []),
    `exec ${executable} "$@"`, "",
  ].join("\n"), { mode: 0o700 });
  return { claude: { driver: "claudeAgent", config: { cli, tools: [] } } };
}

/** `kind` node or rust. The hold file ends a turn when it is written. `startHold`: the engine process waits on a pipe
 * before it runs (`place.started` appears when it does), so a test acts in the moment a turn has begun and no engine
 * has answered; `place.letStart()` lets it go. */
export async function startPlace(kind, format, { reply = "Counted 42 orders.", hold = false, startHold = false, failure = false, env = {}, files = {}, scripted = false, names = BOT_NAMES, prepare, keep = [], calls, capture = false, releasable = false, apart, config: settings = {}, patches } = {}) {
  const root = await mkdtemp(join(tmpdir(), "omb-handoff-run-"));
  const owner = randomBytes(32).toString("base64url");
  const seeded = await seedFixture(root, format, names, patches);
  const environment = randomUUID();
  await prepare?.(root, seeded);
  await writeFile(join(root, "environment-id"), environment);
  for (const [name, content] of Object.entries(files)) await writeFile(join(root, name), typeof content === "function" ? content(environment) : content);
  const gate = hold ? join(root, "finish") : undefined;
  const start = startHold ? { started: join(root, "engine-started"), gate: join(root, "engine-start"), turnsOnly: startHold === "turns" } : undefined;
  if (start) await run("mkfifo", [start.gate]);
  const callsFile = calls ? join(root, "tool-calls.json") : undefined;
  if (calls) await writeFile(callsFile, JSON.stringify(calls(seeded)));
  const instances = await engine(root, { reply, hold: gate, failure: typeof failure === "function" ? failure(seeded) : failure, start, calls: callsFile, capture, release: releasable ? join(root, "release") : undefined, apart: typeof apart === "function" ? apart(seeded) : apart });
  const place = { kind, root, owner, environment, format, seeded, gate, started: start?.started, bot: (name) => seeded.bots[name] };
  place.letStart = async () => { const handle = await open(start.gate, "r+"); await handle.write("go\n"); await handle.close(); };
  if (kind === "node") {
    const node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", ...env },
      undefined, undefined, undefined, undefined, scripted ? { scripted: true } : undefined, [], undefined, undefined, (config, copy) => {
        Object.assign(config, settings);
        if (!scripted) config.instances = { ...config.instances, ...instances };
        copyVerificationWorkspace(root, copy);
        copyFileSync(join(root, "environment-id"), join(copy, "environment-id"));
        for (const name of Object.keys(files)) copyFileSync(join(root, name), join(copy, name));
        for (const name of keep) if (existsSync(join(root, name))) copyFileSync(join(root, name), join(copy, name));
        void mkdir(join(copy, "tmp"), { recursive: true });
      }, { starter: seeded.starter, members: [seeded.starter, ...Object.values(seeded.bots)] });
    Object.assign(place, { node, url: node.info.url, dir: node.info.dataDir });
  } else {
    await writeFile(join(root, "config.json"), JSON.stringify({ ...settings, instances }));
    await mkdir(join(root, "tmp"), { recursive: true });
    const started = await startRust(root, owner, { OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: process.env.PATH, ...env });
    Object.assign(place, { rust: started, url: started.url, dir: root });
    await waitFor(async () => (await request(started.url, "/api/bots?messages=0", { headers: { origin: started.url, [ownerHeader]: owner } })).status === 200, 10_000);
  }
  place.desk = { origin: place.url, [ownerHeader]: owner };
  place.phone = (await pairPhone(place, owner))[0];
  place.close = async () => {
    if (place.kind === "node") await place.node.close();
    else if (place.rust.child.exitCode === null) { await waitForExit(place.rust.child, { signal: "SIGTERM" }); place.rust.lines.close(); }
    await removeTempDir(root);
  };
  place.stopRust = async () => { await waitForExit(place.rust.child, { signal: "SIGTERM" }); place.rust.lines.close(); };
  place.startRust = async (extra = {}) => {
    place.rust = await startRust(root, owner, { OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: process.env.PATH, ...env, ...extra });
    place.url = place.rust.url;
    place.desk = { origin: place.url, [ownerHeader]: owner };
    await waitFor(async () => (await request(place.url, "/api/bots?messages=0", { headers: place.desk })).status === 200, 10_000);
  };
  place.release = () => writeFile(gate, "finish");
  place.callsFile = callsFile;
  place.releaseCalls = () => writeFile(join(root, "release"), "go");
  place.releaseApart = () => writeFile(join(root, "release-apart"), "go");
  return place;
}

export async function startRust(root, owner, env = {}) {
  const child = spawn(binary, [], { stdio: ["pipe", "pipe", "pipe"], env: { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1", ...env } });
  const err = [];
  child.stderr.on("data", (chunk) => err.push(chunk));
  child.stdin.write(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  const lines = createInterface({ input: child.stdout });
  const [line] = await once(lines, "line", { signal: AbortSignal.timeout(15_000) });
  assert.match(line, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  return { child, lines, err, url: line.split(" ").at(-1), dir: root };
}

export const peerKey = (id) => createHash("sha256").update(id).digest("hex").slice(0, 8);

/** The desktop tells the place which of the person's other places may run commands on it. */
export const grant = (place, ids, on = true) => new Promise((resolve, reject) => place.rust.child.stdin.write(JSON.stringify({
  type: "openmausbot:link-commands", on, places: Object.fromEntries(ids.map((id) => ["s" + peerKey(id), true])),
}) + "\n", (error) => (error ? reject(error) : resolve())));

export const phoneHeaders = (token) => ({ authorization: `Bearer ${token}` });
export const jsonHeaders = (extra = {}) => ({ "content-type": "application/json", ...extra });

async function pairPhone(place, owner) {
  const post = (path, body, headers) => request(place.url, path, { method: "POST", headers: jsonHeaders(headers), body: JSON.stringify(body) });
  const invite = await post("/api/auth/pairing", { scopes: ["admin"] }, { origin: place.url, [ownerHeader]: owner });
  assert.equal(invite.status, 200, JSON.stringify(invite));
  const paired = await post("/api/auth/pair", { code: invite.body.code, label: "Admin phone", cookie: false, attemptId: randomUUID() });
  assert.equal(paired.status, 200, JSON.stringify(paired));
  return [{ token: paired.body.token, id: paired.body.session.id }];
}

/** A place that asks `place` is paired, and the sign-in it asks with comes back. */
export async function pairAs(place, computer, kind = "computer", phone = place.phone) {
  const answer = await request(place.url, "/api/bot-link/pair", { method: "POST", headers: jsonHeaders(phoneHeaders(phone.token)), body: JSON.stringify({ computer, name: "Desk", kind }) });
  assert.equal(answer.status, 200, JSON.stringify(answer));
  return answer.body;
}

const linkHeaders = (token, extra = {}) => ({ "content-type": "application/json", authorization: `Bearer ${token}`, "x-omb-bot-link": "3", ...extra });
export const syncOf = (url, token, body, extra) => fetch(`${url}/api/bot-link/sync`, { method: "POST", headers: linkHeaders(token, extra), body: typeof body === "string" ? body : JSON.stringify(body), signal: AbortSignal.timeout(40_000) })
  .then(async (response) => ({ status: response.status, level: response.headers.get("x-omb-bot-link"), body: await response.json().catch(() => null) }));

export const HELLO = (place, bots = []) => ({ t: "hello", place, bots });
export const HANDOFF = (id, to, extra = {}) => ({ t: "handoff", id, to, from: { botId: "far-bot", name: "Far", threadId: "far-thread" }, thread: "t1", text: "Count this week's orders.", mode: "work", origin: { kind: "person" }, ...extra });
export const recordOf = async (place) => JSON.parse(await readFile(join(place.dir, "bot-link.json"), "utf8"));
