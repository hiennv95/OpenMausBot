// Run: OMB_DATA_DIR=$(mktemp -d) node verification/with-upstream.mjs node --experimental-strip-types verification/skill-burger-oracle.mjs
// Skill Burger runs: POST /api/internal/skill-burgers/run and /resume through pinned Node's own route handler
// (createSkillBurgerRuns), with burgers saved in a fixture skills library and fake step executors. Each step records the
// answer, the step rows the chat got, the executor calls and the run folder; the history of each burger comes last.
import assert from "node:assert/strict";
import { mkdirSync, readdirSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { EventEmitter } from "node:events";
import { join } from "node:path";
import { importUpstream } from "./upstream-source.mjs";

const given = process.env.OMB_DATA_DIR;
assert.ok(given, "set OMB_DATA_DIR to an empty temporary folder before the process starts");
const DATA = realpathSync(given);
const { createSkillBurgerRuns } = await importUpstream("server/skill-burger/runs.ts");
const { callWorkflowTool } = await importUpstream("server/drivers/agents-workflow-tool.ts");
/** What run_workflow sends for `args` and says back when the route answers `answer`. */
async function tool(args, answer) {
  const sent = [];
  const apiResponse = async (path, init) => { sent.push({ path, body: JSON.parse(init.body) }); return { ok: answer.status >= 200 && answer.status < 300, body: answer.body }; };
  const said = await callWorkflowTool("run_workflow", args, { client: { apiResponse } });
  return { args, sent, said };
}

const sha = (n) => String(n).repeat(64).slice(0, 64);
const entry = (name, n, tags = ["workflow"]) => ({ name, description: `${name} burger`, source: "skill-burger:bot-a", sha256: sha(n), importedAt: "2026-12-01T00:00:00.000Z", reviewState: "approved", everyBot: true, tags, warnings: [], skippedFiles: [] });
const workflows = {
  "pipe-burger": {
    version: 1, summary: "Pipes values from step to step",
    args: { who: { label: "Who to write to", default: "Ann" }, n: { label: "How many" }, page: {} },
    steps: [
      { id: "s1", label: "Read the list", kind: "shell", run: "json", check: { says: "more than three", rule: { path: "n", op: "gt", value: 3 } } },
      { id: "s2", label: "Mail it", kind: "app", app: "gmail", tool: "send_email", args: { to: { $arg: "who" }, first: { $step: "s1", path: "items.0.id" }, missing: { $step: "s1", path: "nope" }, list: [{ $arg: "n" }, 1] } },
      { id: "s3", label: "Open the page", kind: "browser", action: "open", url: { $arg: "page" } },
      { id: "s4", label: "Open the site", kind: "browser", action: "open", url: "https://example.test/a", where: "vm" },
      { id: "s5", label: "Write the file", kind: "file", path: "out.txt", content: { $step: "s1" } },
      { id: "s6", label: "Show the inputs", kind: "shell", run: "env", cwd: "sub" },
      { id: "s7", label: "Echo what came in", kind: "shell", run: "stdin", stdin: { $step: "s2", path: "args.to" }, where: "vm" },
      { id: "s8", label: "Only when big", kind: "shell", run: "never", when: { $step: "s1", path: "n", op: "lt", value: 2 } },
    ],
  },
  "ask-burger": {
    version: 1, summary: "Asks the bot",
    args: { topic: { label: "The topic", default: "rust" } },
    steps: [
      { id: "draft", label: "Draft it", kind: "ai", deterministic: false, prompt: "Write about {topic} for {nobody}.", input: { $arg: "topic" }, example: "A short note" },
      { id: "route", label: "Pick a route", kind: "decide", cases: ["long", "short"], rules: [{ $step: "draft", path: "words", op: "gt", value: 100, case: "long" }], otherwise: "short" },
      { id: "short_1", label: "Trim it", kind: "shell", run: "trim", when: { $step: "route", path: "case", op: "eq", value: "short" } },
      { id: "long_1", label: "Split it", kind: "shell", run: "split", when: { $step: "route", path: "case", op: "eq", value: "long" } },
      { id: "tone", label: "Pick a tone", kind: "decide", prompt: "Which tone fits {topic}?", cases: ["warm", "plain"], input: { $step: "draft" } },
      { id: "warm_1", label: "Warm it", kind: "shell", run: "warm", when: { $step: "tone", path: "case", op: "eq", value: "warm" } },
      { id: "review", label: "Look it over", kind: "shell", run: "json", check: true },
      { id: "mine", label: "Press the button", kind: "shell", run: "press", where: "yourComputer" },
    ],
  },
  "fail-burger": {
    version: 1, summary: "Fails once",
    args: {},
    steps: [
      { id: "a", label: "First", kind: "shell", run: "plain" },
      { id: "b", label: "Flaky", kind: "shell", run: "flaky" },
      { id: "c", label: "Last", kind: "shell", run: "plain" },
    ],
  },
  "slow-burger": { version: 1, summary: "Too slow", args: {}, steps: [{ id: "a", label: "Wait", kind: "shell", run: "hang", timeoutMs: 1000 }] },
  "cloud-slow-burger": { version: 1, summary: "Too slow on the cloud", args: {}, steps: [{ id: "a", label: "Wait there", kind: "shell", run: "hang", where: "vm", timeoutMs: 1000 }] },
  "big-burger": { version: 1, summary: "Too big", args: {}, steps: [{ id: "a", label: "Dump", kind: "shell", run: "big" }] },
  "check-burger": { version: 1, summary: "Fails its check", args: {}, steps: [{ id: "a", label: "Count", kind: "shell", run: "json", check: { says: "at least ten", rule: { path: "n", op: "gt", value: 9 } } }] },
  "conn-burger": { version: 1, summary: "Needs Slack", args: {}, steps: [{ id: "a", label: "Post", kind: "app", app: "slack", tool: "post", args: {} }, { id: "b", label: "Note", kind: "app", app: "my_crm-tool", tool: "note", args: {} }] },
  "computer-burger": {
    version: 1, summary: "Uses the desktop",
    args: { to: { label: "Who" } },
    steps: [{ id: "a", label: "Send it", kind: "computer", on: "yourComputer", where: "yourComputer", actions: [
      { tool: "launch_app", app: { name: "Mail" } },
      { tool: "click", app: { name: "Mail" }, window: { title: "Inbox" }, element: { role: "button", label: "New message", path: [] } },
      { tool: "type_text", app: { name: "Mail" }, window: { title: "" }, element: { role: "field", label: "To", path: [] }, text: { $arg: "to" } },
      { tool: "hotkey", app: { name: "Mail" }, window: { title: "New Message" }, keys: ["cmd", "shift", "d"] },
    ] }],
  },
  "team-burger": { version: 1, summary: "Hands work out", args: {}, steps: [{ id: "a", label: "Ask Bea", kind: "delegate", tasks: [{ bot: { name: "Bea" }, message: "Check it" }] }] },
  "gone-burger": { version: 1, summary: "Will be removed", args: {}, steps: [{ id: "a", label: "Ask", kind: "ai", deterministic: false, prompt: "Say hi." }, { id: "b", label: "Then", kind: "shell", run: "plain" }] },
};
const root = join(DATA, "skills-library");
const index = {};
let n = 1;
for (const [name, workflow] of Object.entries(workflows)) {
  index[name] = entry(name, n++ % 10);
  mkdirSync(join(root, "skills", name), { recursive: true });
  writeFileSync(join(root, "skills", name, "workflow.json"), JSON.stringify(workflow));
}
index["plain-skill"] = entry("plain-skill", 9, ["notes"]);
mkdirSync(join(root, "skills", "plain-skill"), { recursive: true });
writeFileSync(join(root, "skills", "plain-skill", "workflow.json"), JSON.stringify(workflows["fail-burger"]));
const writeIndex = () => writeFileSync(join(root, "index.json"), `${JSON.stringify(index, null, 2)}\n`);
writeIndex();
const library = { index: readFileSync(join(root, "index.json"), "utf8"), files: Object.fromEntries(readdirSync(join(root, "skills")).map((name) => [name, readFileSync(join(root, "skills", name, "workflow.json"), "utf8")])) };

let calls = [];
let flaky = 0;
const exec = {
  async shell(input) {
    calls.push({ kind: "shell", command: input.command, cwd: input.cwd ?? null, env: input.env, stdin: input.stdin ?? null, where: input.where, tool: input.tool, maxBytes: input.maxBytes });
    if (input.command === "json") return { ok: true, output: ' {"n":5,"items":[{"id":"a1"}]} ' };
    if (input.command === "env") return { ok: true, output: JSON.stringify(input.env) };
    if (input.command === "stdin") return { ok: true, output: input.stdin ?? "" };
    if (input.command === "big") return { ok: false, error: "the output passed 512 KB", tooLarge: true };
    if (input.command === "flaky" && flaky++ === 0) return { ok: false, error: "the disk was busy" };
    if (input.command === "hang") return new Promise((done) => input.signal.addEventListener("abort", () => done({ ok: false, error: "stopped" })));
    return { ok: true, output: `ran ${input.command}` };
  },
  async app(input) {
    calls.push({ kind: "app", app: input.app, tool: input.tool, args: input.args, account: input.account ?? null, maxBytes: input.maxBytes });
    return { ok: true, output: { app: input.app, tool: input.tool, args: input.args } };
  },
  async browser(input) {
    calls.push({ kind: "browser", url: input.url, where: input.where ?? null });
    return { ok: true, output: { url: input.url, where: input.where } };
  },
  async file(input) {
    calls.push({ kind: "file", path: input.path, content: input.content });
    return { ok: true, output: { path: input.path, bytes: input.content.length } };
  },
  async connected() { return ["gmail", "My-CRM_tool"]; },
};
const runs = createSkillBurgerRuns({ dataDir: DATA, root, executors: () => exec });
let events = [];
const turnOf = (botId, threadId) => ({ botId, threadId, cwd: DATA, internal: {}, mayEditBurgers: true, publish: (event) => events.push(event) });

const runDir = join(DATA, "skill-burger-runs");
const tree = () => {
  let names;
  try { names = readdirSync(runDir).sort(); } catch { return {}; }
  return Object.fromEntries(names.map((name) => [name, JSON.parse(readFileSync(join(runDir, name), "utf8"))]));
};
const answers = [];
const steps = [];
const runOf = (from) => answers[from].body.run;
async function call(path, botId, threadId, body) {
  let answer;
  const res = Object.assign(new EventEmitter(), { writableEnded: false, destroyed: false });
  const handled = await runs.internalRoutes(turnOf(botId, threadId))({ req: {}, res, path, method: "POST", readBody: async () => body, json: (_res, status, out) => { answer = { status, body: out }; } });
  assert.ok(handled !== undefined || answer);
  return answer;
}
async function step(op) {
  calls = [];
  events = [];
  let answer = null;
  if (op.op === "run" || op.op === "resume") {
    const body = { ...op.body };
    if (op.from !== undefined) body.run = runOf(op.from);
    answer = await call(op.op === "run" ? "/api/internal/skill-burgers/run" : "/api/internal/skill-burgers/resume", op.bot, op.thread, body);
  } else if (op.op === "age") {
    const file = join(runDir, `${runOf(op.from)}.json`);
    const state = JSON.parse(readFileSync(file, "utf8"));
    state.createdAt = Date.now() - op.ms;
    writeFileSync(file, JSON.stringify(state));
  } else if (op.op === "break") {
    writeFileSync(join(root, "skills", op.name, "workflow.json"), "{ not json");
  } else if (op.op === "fix") {
    writeFileSync(join(root, "skills", op.name, "workflow.json"), JSON.stringify(workflows[op.name]));
  } else if (op.op === "unlist") {
    delete index[op.name];
    writeIndex();
  } else if (op.op === "history") {
    answer = { status: 200, body: runs.history.list(op.name, op.bots ? new Set(op.bots) : undefined) };
  } else if (op.op === "age-history") {
    const file = join(runDir, "history.json");
    const ledger = JSON.parse(readFileSync(file, "utf8"));
    for (const one of ledger[op.name]) if (one.run === runOf(op.from)) one.at = Date.now() - op.ms;
    writeFileSync(file, JSON.stringify(ledger));
  }
  answers.push(answer ?? { status: 0, body: {} });
  const said = op.op === "run" ? await tool({ name: op.body.name, ...(op.body.args ? { args: op.body.args } : {}) }, answer)
    : op.op === "resume" && op.from !== undefined ? await tool({ resume: runOf(op.from), response: op.body.response }, answer) : null;
  steps.push({ op, answer, events, calls, tree: tree(), tool: said });
}

const DAY = 24 * 60 * 60_000;
const ops = [
  { op: "run", bot: "bot-a", thread: "t-a", body: { name: "pipe-burger", args: { n: 7, page: "https://example.test/p", extra: 1 } } },
  { op: "run", bot: "bot-a", thread: "t-a", body: { name: "pipe-burger", args: { page: "ftp://nope" } } },
  { op: "run", bot: "bot-a", thread: "t-a", body: { name: "ask-burger" } },
  { op: "resume", bot: "bot-a", thread: "t-b", from: 2, body: { response: "{\"words\": 40, \"text\": \"hi\"}" } },
  { op: "resume", bot: "bot-a", thread: "t-b", from: 2, body: { response: "maybe" } },
  { op: "resume", bot: "bot-a", thread: "t-b", from: 2, body: { response: " 'WARM' " } },
  { op: "resume", bot: "bot-a", thread: "t-b", from: 2, body: { response: "fail: the count is wrong" } },
  { op: "resume", bot: "bot-a", thread: "t-b", from: 2, body: { response: "fixed it" } },
  { op: "resume", bot: "bot-a", thread: "t-b", from: 2, body: { response: "pass, looks right" } },
  { op: "resume", bot: "bot-a", thread: "t-b", from: 2, body: { response: "pressed it" } },
  { op: "resume", bot: "bot-a", thread: "t-b", from: 2, body: { response: "again" } },
  { op: "run", bot: "bot-a", thread: "t-a", body: { name: "ask-burger", args: { topic: "go" } } },
  { op: "resume", bot: "bot-a", thread: "t-a", from: 11, body: { response: "{\"words\": 400}" } },
  { op: "run", bot: "bot-a", thread: "t-a", body: { name: "ask-burger" } },
  { op: "resume", bot: "bot-a", thread: "t-a", from: 13, body: { response: "{\"words\": 4}" } },
  { op: "resume", bot: "bot-a", thread: "t-a", from: 13, body: { response: "plain" } },
  { op: "resume", bot: "bot-a", thread: "t-a", from: 13, body: { response: "trimmed by hand" } },
  { op: "run", bot: "bot-a", thread: "t-a", body: { name: "fail-burger" } },
  { op: "resume", bot: "bot-b", thread: "t-a", from: 17, body: { response: "mine now" } },
  { op: "resume", bot: "bot-a", thread: "t-a", from: 17, body: { response: "freed the disk" } },
  { op: "run", bot: "bot-a", thread: "t-a", body: { name: "slow-burger" } },
  { op: "run", bot: "bot-a", thread: "t-a", body: { name: "cloud-slow-burger" } },
  { op: "run", bot: "bot-a", thread: "t-a", body: { name: "big-burger" } },
  { op: "run", bot: "bot-a", thread: "t-a", body: { name: "check-burger" } },
  { op: "run", bot: "bot-a", thread: "t-a", body: { name: "conn-burger" } },
  { op: "run", bot: "bot-a", thread: "t-a", body: { name: "computer-burger", args: { to: "bea@example.test" } } },
  { op: "resume", bot: "bot-a", thread: "t-a", from: 25, body: { response: "sent it by hand" } },
  { op: "run", bot: "bot-a", thread: "t-a", body: { name: "team-burger" } },
  { op: "run", bot: "bot-a", thread: "t-a", body: { name: "plain-skill" } },
  { op: "run", bot: "bot-a", thread: "t-a", body: { name: "no-such-burger" } },
  { op: "run", bot: "bot-a", thread: "t-a", body: { name: "" } },
  { op: "run", bot: "bot-a", thread: "t-a", body: { name: "pipe-burger", other: 1 } },
  { op: "resume", bot: "bot-a", thread: "t-a", body: { run: "x", response: "y", more: 1 } },
  { op: "resume", bot: "bot-a", thread: "t-a", body: { run: "00000000-0000-0000-0000-000000000000", response: "y" } },
  { op: "run", bot: "bot-a", thread: "t-a", body: { name: "gone-burger" } },
  { op: "age", from: 34, ms: DAY + 60_000 },
  { op: "resume", bot: "bot-a", thread: "t-a", from: 34, body: { response: "late" } },
  { op: "run", bot: "bot-a", thread: "t-a", body: { name: "check-burger" } },
  { op: "age", from: 37, ms: 3 * DAY },
  { op: "resume", bot: "bot-a", thread: "t-a", from: 37, body: { response: "fixed" } },
  { op: "run", bot: "bot-a", thread: "t-a", body: { name: "gone-burger" } },
  { op: "break", name: "gone-burger" },
  { op: "resume", bot: "bot-a", thread: "t-a", from: 40, body: { response: "hi" } },
  { op: "fix", name: "gone-burger" },
  { op: "resume", bot: "bot-a", thread: "t-a", from: 40, body: { response: "hi" } },
  { op: "run", bot: "bot-a", thread: "t-a", body: { name: "gone-burger" } },
  { op: "unlist", name: "gone-burger" },
  { op: "resume", bot: "bot-a", thread: "t-a", from: 45, body: { response: "hi" } },
  { op: "run", bot: "bot-b", thread: "t-c", body: { name: "fail-burger" } },
  { op: "age-history", name: "ask-burger", from: 13, ms: 2 * DAY },
  { op: "history", name: "pipe-burger" },
  { op: "history", name: "ask-burger" },
  { op: "history", name: "fail-burger", bots: ["bot-b"] },
  { op: "history", name: "fail-burger" },
  { op: "history", name: "gone-burger" },
];
for (const op of ops) await step(op);
const canned = { status: 200, body: { protocolVersion: 1, ok: true, status: "ok", run: "r", steps: [] } };
const toolCases = [];
for (const args of [{ name: "x", args: { resume: "r1", response: "hi" } }, { resume: " r2 ", response: { a: 1 } }, { resume: "r3" }, { resume: "r4", response: null }, { name: 5 }, {}, { name: "x", args: [1] }, { name: "x", args: { who: "Bo" } }]) toolCases.push(await tool(args, canned));
toolCases.push(await tool({ name: "x" }, { status: 500, body: {} }));
toolCases.push(await tool({ name: "x" }, { status: 200, body: { error: "odd" } }));
toolCases.push(await tool({ name: "x" }, { status: 200, body: { protocolVersion: 1, ok: true, status: "cancelled", run: "r", steps: [{ id: "a", label: "A", state: "not_taken" }, { id: "b", label: "B", state: "weird", case: "c" }] } }));
toolCases.push(await tool({ name: "x" }, { status: 200, body: { protocolVersion: 1, ok: true, status: "needs_input", run: "r", steps: [], requiresInput: { type: "teammates", step: "a", label: "A", prompt: "Wait.", resumeToken: "r" } } }));
toolCases.push(await tool({ name: "x" }, { status: 200, body: { protocolVersion: 1, ok: true, status: "ok", run: "r", steps: [], output: "x".repeat(5000), defaults: [{ name: "a", value: 1 }, { name: "b", value: "two" }] } }));
toolCases.push(await tool({ name: "x" }, { status: 200, body: { protocolVersion: 1, ok: false, run: "r", steps: [], error: { type: "runtime_error", message: "No." } } }));
const hide = (text) => text.split(DATA).join("<DATA>").split(given).join("<DATA>");
const ids = new Map();
const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g;
const maskText = (text) => text.replace(UUID, (id) => { if (!ids.has(id)) ids.set(id, `<RUN${ids.size + 1}>`); return ids.get(id); });
const mask = (value, key) => {
  if (typeof value === "number" && ["createdAt", "at", "startedAt"].includes(key)) return 0;
  if (typeof value === "string") return maskText(value);
  if (Array.isArray(value)) return value.map((item) => mask(item));
  if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([name, item]) => [maskText(name), mask(item, name)]));
  return value;
};
process.stdout.write(hide(JSON.stringify({ library, steps: steps.map(({ op, ...rest }) => ({ op, ...mask(rest) })), toolCases }, null, 1)));
