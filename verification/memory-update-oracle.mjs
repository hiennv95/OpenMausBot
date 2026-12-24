// Run: OMB_DATA_DIR=$(mktemp -d) node verification/with-upstream.mjs node --experimental-strip-types verification/memory-update-oracle.mjs
import assert from "node:assert/strict";
import { mkdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { join } from "node:path";
import { importUpstream } from "./upstream-source.mjs";

const root = process.env.OMB_DATA_DIR;
assert.ok(root, "set OMB_DATA_DIR to an empty temporary folder before the process starts");
const real = realpathSync(root);

const { json, readBody } = await importUpstream("server/harness/http.ts");
const { dispatchRoutes } = await importUpstream("server/routes/table.ts");
const { createInternalMemoryRoutes } = await importUpstream("server/routes/internal-memory.ts");
const { scopedMemoryUpdate } = await importUpstream("server/thread-notes.ts");
const { memoryDate } = await importUpstream("server/workspace.ts");

const BOT = "bot-u";
const SIDE = "t-side";
const crowded = [
  "# Memory",
  "Hand-written line without a date",
  "- 2026-01-01 · from setup · allergic to peanuts",
  ...Array.from({ length: 205 }, (_, i) => `- 2020-01-${String((i % 28) + 1).padStart(2, "0")} · old fact number ${i}`),
  "",
].join("\n");
/** [label, thread, body] or an action: ["RAW", path, text]. */
const STEPS = [
  ["append", "t-main", { action: "append", text: "likes tea" }],
  ["append with until", "t-main", { action: "append", text: "- in Lisbon this week", until: "2099-12-31" }],
  ["until not a day", "t-main", { action: "append", text: "x", until: "2026-02-30" }],
  ["until with replace", "t-main", { action: "replace", text: "x", oldText: "likes tea", until: "2099-01-01" }],
  ["blank text", "t-main", { action: "append", text: "   " }],
  ["old text with append", "t-main", { action: "append", text: "x", oldText: "y" }],
  ["unknown action", "t-main", { action: "rewrite", text: "x" }],
  ["text with remove", "t-main", { action: "remove", oldText: "tea", text: "x" }],
  ["replace inside a dated entry", "t-main", { action: "replace", oldText: "likes tea", text: "likes green tea" }],
  ["replace with a typed prefix", "t-main", { action: "replace", oldText: "likes green tea", text: "- 2001-01-01 · from me · likes green tea a lot" }],
  ["replace a missing passage", "t-main", { action: "replace", oldText: "likes coffee", text: "x" }],
  ["write notes by hand", "RAW", "MEMORY.md", "# Memory\n\n- Ana runs finance\n- Bo runs sales\n- 2026-03-01 · from chat · prefers mornings · updated 2026-03-02\n- Bo runs sales\n"],
  ["replace a passage found twice", "t-main", { action: "replace", oldText: "Bo runs sales", text: "Bo runs ops" }],
  ["remove a whole hand-written note", "t-main", { action: "remove", oldText: "Ana runs finance" }],
  ["remove part of a dated entry", "t-main", { action: "remove", oldText: " mornings" }],
  ["remove the rest of that entry", "t-main", { action: "remove", oldText: "prefers" }],
  ["replace a hand-written line", "t-main", { action: "replace", oldText: "- Bo runs sales\n- Bo", text: "- Bo runs sales\n- Cy" }],
  ["append for supersede", "t-main", { action: "append", text: "works from Porto" }],
  ["supersede", "t-main", { action: "supersede", oldText: "works from Porto", text: "works from Lisbon", until: "2099-06-30" }],
  ["supersede what is struck", "t-main", { action: "supersede", oldText: "~~works from Porto", text: "x" }],
  ["supersede two lines", "t-main", { action: "supersede", oldText: "runs sales\n- Cy", text: "x" }],
  ["supersede a hand-written line", "t-main", { action: "supersede", oldText: "Cy runs sales", text: "Cy runs design" }],
  ["text too long", "t-main", { action: "append", text: "y".repeat(1001) }],
  ["text with too many lines", "t-main", { action: "append", text: Array.from({ length: 21 }, (_, i) => `line ${i}`).join("\n") }],
  ["a secret is hidden", "t-main", { action: "append", text: "deploy key sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGH-xyz" }],
  ["fill the notes", "RAW", "MEMORY.md", crowded],
  ["append past the limit", "t-main", { action: "append", text: "newest fact" }],
  ["supersede an archived entry", "t-main", { action: "supersede", oldText: "old fact number 0", text: "fact number 0, corrected" }],
  ["a conversation's own notes", SIDE, { action: "append", text: "client is Acme" }],
  ["a passage only in MEMORY.md", SIDE, { action: "replace", oldText: "newest fact", text: "newest fact, edited" }],
  ["a passage in the conversation's notes", SIDE, { action: "replace", oldText: "client is Acme", text: "client is Acme Ltd" }],
  ["everywhere", SIDE, { action: "append", text: "the person likes short answers", scope: "everywhere" }],
  ["scope thread, missing passage", SIDE, { action: "replace", oldText: "not here", text: "x", scope: "thread" }],
  ["a topic note", "RAW", "memory/people.md", "# People\n\n- Acme's contact is Dee\n- unrelated\n"],
  ["forget", SIDE, { action: "forget", oldText: "Acme" }],
  ["forget too short", SIDE, { action: "forget", oldText: "ab" }],
  ["forgotten before", "RAW", "../../profile-learned.json", `${JSON.stringify({ learned: [], removed: ["likes green tea"], forgotten: ["green tea", "sailing"] }, null, 2)}\n`],
  ["said again", "t-main", { action: "append", text: "likes green tea" }],
  ["memory off", "t-off", { action: "append", text: "x" }],
];

const workspace = join(real, "workspaces", BOT);
let current;
const routes = () => createInternalMemoryRoutes({
  readBody: async () => current.body,
  cloudPersonalOwnTurnRefusal: () => false,
  memoryEnabled: current.thread !== "t-off",
  cloudGuestDriven: () => false,
  outsideStaysHere: "",
  submitOutsideMemory: () => ({ status: 500, body: {} }),
  roomCanFeedBot: () => true,
  ownersWrite: (write) => write(),
  prepareMemoryWrite: (body) => () => scopedMemoryUpdate(BOT, body, { source: "a test", aboutMe: null, prefer: null }, current.thread === SIDE ? { botId: BOT, threadId: SIDE } : null),
  appendLog: () => ({ ok: false }),
  onThreadSaved: () => {},
});
const server = createServer(async (req, res) => {
  const url = new URL(req.url, "http://localhost");
  try {
    const handled = await dispatchRoutes([routes()], { req, res, url, path: url.pathname, method: req.method, auth: { kind: "loopback" }, json, readBody });
    if (!handled) json(res, 404, { error: "passed on" });
  } catch (error) {
    json(res, 500, { error: String(error) });
  }
});
await new Promise((ready) => server.listen(0, "127.0.0.1", ready));
const read = (path) => { try { return readFileSync(join(workspace, path), "utf8"); } catch { return null; } };
const outcomes = [];
try {
  for (const [label, thread, body, text] of STEPS) {
    if (thread === "RAW") {
      mkdirSync(join(workspace, body, ".."), { recursive: true });
      writeFileSync(join(workspace, body), text);
      outcomes.push({ label, step: [thread, body, text] });
      continue;
    }
    current = { thread, body };
    const response = await fetch(`http://127.0.0.1:${server.address().port}/api/internal/memory`, { method: "POST", body: JSON.stringify(body) });
    outcomes.push({
      label, step: [thread, body], status: response.status, answer: await response.json(),
      files: { index: read("MEMORY.md"), archive: read("memory/archive.md"), thread: read(`memory/threads/${SIDE}.md`), people: read("memory/people.md") },
    });
  }
  assert.deepEqual(outcomes.filter((outcome) => outcome.status === 500), []);
  const learned = readFileSync(join(real, "profile-learned.json"), "utf8");
  const text = JSON.stringify({ reference: "verification/upstream.lock", today: memoryDate(), steps: STEPS.map(([label]) => label), outcomes, learned }, null, 1);
  process.stdout.write(`${text.replaceAll(real, "<root>")}\n`);
} finally {
  server.close();
}
