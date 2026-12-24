// Run: OMB_DATA_DIR=$(mktemp -d) node verification/with-upstream.mjs node --experimental-strip-types verification/skill-burger-edit-oracle.mjs
// workflow_edit and its Undo: POST /api/internal/skill-burgers/edit and /undo through pinned Node's own route handler
// (createSkillBurgerRuns) on burgers saved in a fixture skills library, with what the workflow_edit tool says back. Each
// step records the answer and every file of the library.
import assert from "node:assert/strict";
import { lstatSync, readdirSync, readFileSync, realpathSync } from "node:fs";
import { EventEmitter } from "node:events";
import { join } from "node:path";
import { importUpstream } from "./upstream-source.mjs";

const given = process.env.OMB_DATA_DIR;
assert.ok(given, "set OMB_DATA_DIR to an empty temporary folder before the process starts");
const DATA = realpathSync(given);
const { createSkillBurgerRuns } = await importUpstream("server/skill-burger/runs.ts");
const { saveWorkflowSkill } = await importUpstream("server/skill-burger/store.ts");
const { skillsLibraryRoot } = await importUpstream("server/skill-library.ts");
const { callWorkflowTool } = await importUpstream("server/drivers/agents-workflow-tool.ts");

const ROOT = skillsLibraryRoot();
const burgers = {
  "triage-burger": {
    version: 1, summary: "Sorts a request. And files it!", args: { topic: { default: "billing", label: "Topic" }, who: {} },
    steps: [
      { id: "a", label: "Read the request", kind: "shell", run: "cat request.txt\nsecond line", where: "vm", check: { says: "it has text  in it", rule: { op: "exists" } } },
      { id: "route", label: "Which team", kind: "decide", cases: ["sales", "support"], prompt: "Which team should take {topic}?", input: { $step: "a" } },
      { id: "sales_1", label: "Tell sales", kind: "app", app: "slack", tool: "send_message", args: { text: { $arg: "topic" } }, when: { $step: "route", path: "case", op: "eq", value: "sales" } },
      { id: "support_1", label: "Open a ticket", kind: "app", app: "linear", tool: "create_issue", args: { title: { $arg: "who" } }, when: { $step: "route", path: "case", op: "eq", value: "support" } },
      { id: "note", label: "Write it down", kind: "file", path: "notes/log.md", content: "logged", where: "bot" },
      { id: "draft", label: "Draft a reply", kind: "ai", deterministic: false, prompt: "Reply about {topic}." },
      { id: "look", label: "Open the page", kind: "browser", action: "open", url: "https://example.test/x", where: "browser" },
      { id: "ask", label: "Ask Bea", kind: "delegate", tasks: [{ bot: { name: "Bea", role: "reviewer" }, message: ["Check ", { $arg: "topic" }, "  now"], doneWhen: "checked" }, { bot: { name: "Rio" }, message: "Look too" }], review: { rounds: 2, example: "Good  one" } },
      { id: "desk", label: "Save it", kind: "computer", on: "yourComputer", actions: [{ tool: "hotkey", app: { name: "Mail" }, window: { title: "Draft" }, keys: ["cmd", "s"] }] },
      { id: "rules", label: "Big or small", kind: "decide", cases: ["big", "small"], rules: [{ $step: "a", path: "n", op: "gt", value: 3, case: "big" }], otherwise: "small" },
    ],
  },
  "simple-burger": { version: 1, summary: "One step", args: {}, steps: [{ id: "a", label: "Only", kind: "shell", run: "echo OMB_ARG_X" }] },
  "full-burger": { version: 1, summary: "Many steps", args: {}, steps: Array.from({ length: 40 }, (_, index) => ({ id: `s${index}`, label: `Step ${index}`, kind: "shell", run: "true" })) },
};
for (const [name, workflow] of Object.entries(burgers)) {
  const saved = saveWorkflowSkill({ workflow, botIds: [], name, origin: name === "simple-burger" ? undefined : "bot-a" });
  assert.ok(!("error" in saved), `${name}: ${JSON.stringify(saved)}`);
}

const runs = createSkillBurgerRuns({ dataDir: DATA, root: ROOT, executors: () => ({}) });
let mayEdit = true;
const turn = () => ({ botId: "bot-a", threadId: "t-a", cwd: DATA, internal: {}, mayEditBurgers: mayEdit, publish: () => {} });
async function call(path, body) {
  let answer;
  const res = Object.assign(new EventEmitter(), { writableEnded: false, destroyed: false });
  await runs.internalRoutes(turn())({ req: {}, res, path, method: "POST", readBody: async () => body, json: (_res, status, out) => { answer = { status, body: out }; } });
  return answer;
}

const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g;
const ISO = /\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z/g;
const ids = new Map();
const maskText = (text) => text.split(DATA).join("<DATA>").split(given).join("<DATA>").replace(ISO, "<ISO>").replace(UUID, (id) => { if (!ids.has(id)) ids.set(id, `<UUID${ids.size + 1}>`); return ids.get(id); });
const tree = () => {
  const out = [];
  const walk = (dir) => {
    for (const name of readdirSync(dir).sort()) {
      const full = join(dir, name);
      const info = lstatSync(full);
      if (info.isDirectory()) {
        out.push({ path: full.slice(ROOT.length), kind: "dir" });
        walk(full);
      } else out.push({ path: full.slice(ROOT.length), kind: "file", mode: info.mode & 0o777, text: readFileSync(full, "utf8") });
    }
  };
  walk(ROOT);
  return out;
};
const fixture = tree();
const undos = [];
const STEPS = [
  { name: "triage-burger", action: "add_case", decide: { after: "a", label: "Urgent or not", prompt: "Is it urgent?", input: { $step: "a", path: "text" } }, case: "Urgent", steps: [{ id: "x", label: "Page someone", kind: "shell", run: "page" }, { label: "Say who", kind: "ai", deterministic: false, prompt: "Who?", input: { $step: "x" } }] },
  { name: "triage-burger", action: "add_case", decide: { id: "route" }, case: " billing ", steps: [{ label: "Bill it", kind: "app", app: "stripe", tool: "create_invoice", args: {} }] },
  { name: "triage-burger", action: "add_case", decide: { id: "route" }, case: "sales", steps: [{ label: "Log the sale", kind: "file", path: "sales.md", content: { $step: "a" } }] },
  { name: "triage-burger", action: "add_case", decide: { label: "At the end" }, case: "Late", steps: [] },
  { name: "triage-burger", action: "set_when", step: "note", when: { $step: "a", path: "n", op: "gt", value: 2 } },
  { name: "triage-burger", action: "set_when", step: "note", when: null },
  { name: "triage-burger", action: "remove_case", decide: "route", case: "support" },
  { name: "triage-burger", action: "remove_case", decide: "rules", case: "big" },
  { name: "triage-burger", action: "remove_case", decide: "rules", case: "small" },
  { name: "triage-burger", action: "remove_case", decide: "d1", case: "Urgent" },
  { undo: 0 },
  { undo: 0 },
  { undo: 1 },
  { undo: "nope" },
  { undo: "" },
  { name: "simple-burger", action: "set_when", step: "a", when: { $step: "a", op: "exists" } },
  { undo: 15 },
  { name: "simple-burger", action: "set_when", step: "a", when: null },
  { undo: 17 },
  { name: "simple-burger", action: "set_when", step: "a", when: { $step: "a", op: "exists" } },
  { name: "simple-burger", action: "set_when", step: "a", when: null },
  { undo: 19 },
  { name: "full-burger", action: "add_case", decide: { id: "s1" }, case: "x", steps: [] },
  { name: "full-burger", action: "add_case", decide: { after: "s39" }, case: "x", steps: [] },
  { name: "triage-burger", action: "add_case", decide: { id: "route" }, case: "desk", steps: [{ label: "Click it", kind: "computer", on: "yourComputer", actions: [{ tool: "click", app: { name: "Mail" }, element: { role: "button", label: "Send", path: [] } }] }] },
  { name: "triage-burger", action: "add_case", decide: { id: "nope" }, case: "x", steps: [] },
  { name: "triage-burger", action: "add_case", decide: { id: "a" }, case: "x", steps: [] },
  { name: "triage-burger", action: "add_case", decide: { after: "nope" }, case: "x", steps: [] },
  { name: "triage-burger", action: "set_when", step: "nope", when: null },
  { name: "triage-burger", action: "remove_case", decide: "a", case: "x" },
  { name: "triage-burger", action: "add_case", decide: { id: "route" }, case: "x", steps: [{ label: "No run", kind: "shell" }] },
  { name: "triage-burger", action: "add_case", decide: { id: "route" }, case: "x", steps: [{ label: "Odd", kind: "teleport" }] },
  { name: "triage-burger", action: "add_case", decide: { id: "route" }, case: "x", steps: ["not a step"] },
  { name: "triage-burger", action: "add_case", decide: { id: "route" }, case: "!bad", steps: [] },
  { name: "triage-burger", action: "add_case", decide: { id: "Bad Id" }, case: "x", steps: [] },
  { name: "triage-burger", action: "add_case", decide: { id: "route", extra: 1 }, case: "x", steps: [] },
  { name: "triage-burger", action: "add_case", case: "x", steps: [] },
  { name: "triage-burger", action: "set_when", step: "a", when: { $step: "a", op: "near" } },
  { name: "triage-burger", action: "set_when", step: "a" },
  { name: "triage-burger", action: "teleport" },
  { name: "triage-burger" },
  { name: "triage-burger", action: "set_when", step: "a", when: null, extra: true },
  { action: "set_when", step: "a", when: null },
  { name: 5, action: "set_when", step: "a", when: null },
  { name: "no-such-burger", action: "set_when", step: "a", when: null },
  { mayEdit: false },
  { name: "triage-burger", action: "set_when", step: "a", when: null },
  { undo: 20 },
  { mayEdit: true },
];
const steps = [];
for (const [index, op] of STEPS.entries()) {
  if ("mayEdit" in op) {
    mayEdit = op.mayEdit;
    undos.push(null);
    steps.push({ op });
    continue;
  }
  const undoing = "undo" in op;
  const body = undoing ? { undo: typeof op.undo === "number" ? undos[op.undo] ?? "missing" : op.undo } : op;
  const answer = await call(undoing ? "/api/internal/skill-burgers/undo" : "/api/internal/skill-burgers/edit", body);
  undos.push(answer.body.undo ?? null);
  const args = undoing ? { action: "undo", undo: body.undo } : op;
  const said = await callWorkflowTool("workflow_edit", args, { client: { apiResponse: async () => ({ ok: answer.status >= 200 && answer.status < 300, body: answer.body }) } });
  steps.push({ op, body: JSON.parse(maskText(JSON.stringify(body))), answer: JSON.parse(maskText(JSON.stringify(answer))), said: JSON.parse(maskText(JSON.stringify(said))), tree: JSON.parse(maskText(JSON.stringify(tree()))), index });
}
process.stdout.write(`${JSON.stringify({ upstream: "pinned", fixture: JSON.parse(JSON.stringify(fixture).split(DATA).join("<DATA>")), steps }, null, 1)}\n`);
process.exit(0);
