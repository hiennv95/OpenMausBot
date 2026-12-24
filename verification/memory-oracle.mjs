// Run: OMB_DATA_DIR=$(mktemp -d) node verification/with-upstream.mjs node --experimental-strip-types verification/memory-oracle.mjs
import assert from "node:assert/strict";
import { mkdirSync, readFileSync, realpathSync, rmSync, symlinkSync, utimesSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { join } from "node:path";
import { importUpstream } from "./upstream-source.mjs";

const root = process.env.OMB_DATA_DIR;
assert.ok(root, "set OMB_DATA_DIR to an empty temporary folder before the process starts");
const real = realpathSync(root);

const { json, readBody } = await importUpstream("server/harness/http.ts");
const { dispatchRoutes } = await importUpstream("server/routes/table.ts");
const { createBotMemoryRoutes } = await importUpstream("server/routes/bot-memory.ts");
const { createInternalMemoryRoutes } = await importUpstream("server/routes/internal-memory.ts");
const { appendMemoryLog } = await importUpstream("server/workspace.ts");
const { hashMemoryText } = await importUpstream("server/memory-store.ts");
const { flushAllMemoryJournals } = await importUpstream("server/memory-journal.ts");

const hash = (text) => hashMemoryText(text);
const INDEX_V1 = "# Memory\n\n- likes tea\n- works on Fridays\n";
const PEOPLE_V1 = "# People\n\n- Ana runs finance\n- Bo runs sales\n- Cy runs support\n";
const big = "x".repeat(300 * 1024);
const secret = "The deploy key is sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGH-xyz kept here.\n";

/** Steps: a request [label, method, path, body?], or an action the replay performs the same way. */
const STEPS = [
  ["fresh overview", "GET", "/api/bots/bot-a/memory"],
  ["unknown bot", "GET", "/api/bots/nope/memory"],
  ["unknown bot file", "GET", "/api/bots/nope/memory/file?path=MEMORY.md"],
  ["read missing index", "GET", "/api/bots/bot-a/memory/file?path=MEMORY.md"],
  ["write index", "PUT", "/api/bots/bot-a/memory/file", { path: "MEMORY.md", text: INDEX_V1 }],
  ["read index", "GET", "/api/bots/bot-a/memory/file"],
  ["write topic", "PUT", "/api/bots/bot-a/memory/file", { path: "memory/people.md", text: PEOPLE_V1 }],
  ["stale hash", "PUT", "/api/bots/bot-a/memory/file", { path: "memory/people.md", text: "lost\n", expectedHash: hash("old") }],
  ["right hash", "PUT", "/api/bots/bot-a/memory/file", { path: "memory/people.md", text: PEOPLE_V1.replace("Bo runs sales", "Bo runs sales and ops"), expectedHash: hash(PEOPLE_V1) }],
  ["same text again", "PUT", "/api/bots/bot-a/memory/file", { path: "memory/people.md", text: PEOPLE_V1.replace("Bo runs sales", "Bo runs sales and ops") }],
  ["path outside", "PUT", "/api/bots/bot-a/memory/file", { path: "../escape.md", text: "x" }],
  ["path too deep", "PUT", "/api/bots/bot-a/memory/file", { path: "memory/a/b.md", text: "x" }],
  ["not markdown", "PUT", "/api/bots/bot-a/memory/file", { path: "notes.txt", text: "x" }],
  ["topic name with a dot first", "PUT", "/api/bots/bot-a/memory/file", { path: "memory/.hidden.md", text: "x" }],
  ["thread notes through the file route", "PUT", "/api/bots/bot-a/memory/file", { path: "memory/threads/t1.md", text: "x" }],
  ["read thread notes through the file route", "GET", "/api/bots/bot-a/memory/file?path=memory/threads/t1.md"],
  ["text not a string", "PUT", "/api/bots/bot-a/memory/file", { path: "MEMORY.md", text: 5 }],
  ["too large", "PUT", "/api/bots/bot-a/memory/file", { path: "memory/big.md", text: big }],
  ["a secret is hidden", "PUT", "/api/bots/bot-a/memory/file", { path: "memory/keys.md", text: secret }],
  ["a log", "PUT", "/api/bots/bot-a/memory/file", { path: "memory/log/2026-12-01.md", text: "- 09:00 · started\n" }],
  ["delete the index", "DELETE", "/api/bots/bot-a/memory/file?path=MEMORY.md"],
  ["delete a topic", "DELETE", "/api/bots/bot-a/memory/file?path=memory/keys.md"],
  ["delete a missing topic", "DELETE", "/api/bots/bot-a/memory/file?path=memory/none.md"],
  ["journal", "GET", "/api/bots/bot-a/memory/journal?limit=3"],
  ["undo the deletion", "REVERT", "bot-a", 0],
  ["undo the edit of people", "REVERT", "bot-a", { path: "memory/people.md", kind: "edited" }],
  ["edit people again", "PUT", "/api/bots/bot-a/memory/file", { path: "memory/people.md", text: "# People\n\n- Ana runs finance and hiring\n- Bo runs sales\n- Cy runs support\n- Di runs legal\n" }],
  ["edit people at the end", "PUT", "/api/bots/bot-a/memory/file", { path: "memory/people.md", text: "# People\n\n- Ana runs finance and hiring\n- Bo runs sales\n- Cy runs support\n- Di runs legal\n- Ed runs design\n" }],
  ["undo the first of two edits", "REVERT", "bot-a", { path: "memory/people.md", kind: "edited", nth: 1 }],
  ["change the same line again", "PUT", "/api/bots/bot-a/memory/file", { path: "memory/people.md", text: "# People\n\n- Ana runs finance, hiring and payroll\n- Bo runs sales\n- Cy runs support\n- Di runs legal\n" }],
  ["undo a change whose lines changed again", "REVERT", "bot-a", { path: "memory/people.md", kind: "edited", nth: 2 }],
  ["undo what is already undone", "REVERT", "bot-a", { path: "memory/people.md", kind: "edited", nth: 1, again: true }],
  ["undo the creation of the log", "REVERT", "bot-a", { path: "memory/log/2026-12-01.md", kind: "created" }],
  ["undo a change that cannot be undone", "REVERT", "bot-a", { path: "memory/keys.md", kind: "created" }],
  ["a file written outside the panel with a secret", "RAW", "bot-a", "memory/raw.md", "pass sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGH-xyz\n"],
  ["edit that file", "PUT", "/api/bots/bot-a/memory/file", { path: "memory/raw.md", text: "pass hidden\n" }],
  ["undo an edit whose earlier text held a secret", "REVERT", "bot-a", { path: "memory/raw.md", kind: "edited" }],
  ["undo an unknown change", "POST", "/api/bots/bot-a/memory/journal/no-such-change/revert"],
  ["old whole-file write", "PUT", "/api/bots/bot-a/memory", { text: "# Memory\n\n- likes coffee now\n" }],
  ["old whole-file write too large", "PUT", "/api/bots/bot-a/memory", { text: big }],
  ["capacity", "GET", "/api/bots/bot-a/memory/capacity"],
  ["thread notes, missing", "GET", "/api/bots/bot-a/memory/thread/t1"],
  ["thread notes, write", "PUT", "/api/bots/bot-a/memory/thread/t1", { text: "- this chat is about the launch\n" }],
  ["thread notes, stale hash", "PUT", "/api/bots/bot-a/memory/thread/t1", { text: "x\n", expectedHash: hash("") }],
  ["thread notes, read", "GET", "/api/bots/bot-a/memory/thread/t1"],
  ["thread notes, another bot's thread", "GET", "/api/bots/bot-b/memory/thread/t1"],
  ["thread notes, unknown thread", "GET", "/api/bots/bot-a/memory/thread/t9"],
  ["thread notes, delete", "DELETE", "/api/bots/bot-a/memory/thread/t1"],
  ["other bot reads its own index", "GET", "/api/bots/bot-b/memory/file?path=MEMORY.md"],
  ["other bot journal is its own", "GET", "/api/bots/bot-b/memory/journal"],
  ["link a topic to the other bot", "LINK", "bot-b", "memory/stolen.md", "bot-a", "memory/people.md"],
  ["read through the link", "GET", "/api/bots/bot-b/memory/file?path=memory/stolen.md"],
  ["write through the link", "PUT", "/api/bots/bot-b/memory/file", { path: "memory/stolen.md", text: "x\n" }],
  ["link bot-c's memory folder to bot-a's", "LINKDIR", "bot-c", "bot-a"],
  ["read through the linked folder", "GET", "/api/bots/bot-c/memory/file?path=memory/people.md"],
  ["bad bot id in the path", "GET", "/api/bots/bot.a/memory"],
  ["log a line", "LOG", "bot-a", { text: "Shipped the launch notes" }],
  ["log nothing", "LOG", "bot-a", { text: "  " }],
  ["log a secret", "LOG", "bot-a", { text: "token sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGH-xyz used" }],
  ["log with memory off", "LOG", "bot-off", { text: "x" }],
  ["set times", "TOUCH", "bot-a", [["MEMORY.md", 1767000000000], ["memory/people.md", 1767000300000]]],
  ["overview at the end", "GET", "/api/bots/bot-a/memory"],
  ["journal at the end", "GET", "/api/bots/bot-a/memory/journal"],
];

const workspaces = join(real, "workspaces");
const bots = new Set(["bot-a", "bot-b", "bot-c", "bot-off"]);
const routes = [
  createBotMemoryRoutes({
    bot: (id) => (bots.has(id) ? { id } : undefined),
    taskByThread: (_bot, thread) => (thread === "t1" ? { title: "Launch" } : undefined),
    upkeep: { status: () => ({}), tidy: async () => ({}) },
    aboutMe: () => "",
    saveAboutMe: () => {},
    threadNotes: { owns: (bot, thread) => bot === "bot-a" && thread === "t1", scoped: () => false },
  }),
];
let logBot = "bot-a";
const internal = () => createInternalMemoryRoutes({
  readBody: async () => pendingBody,
  cloudPersonalOwnTurnRefusal: () => false,
  memoryEnabled: logBot !== "bot-off",
  cloudGuestDriven: () => false,
  outsideStaysHere: "",
  submitOutsideMemory: () => ({ status: 500, body: {} }),
  roomCanFeedBot: () => true,
  ownersWrite: (write) => write(),
  prepareMemoryWrite: () => () => ({ ok: false }),
  appendLog: (text) => appendMemoryLog(logBot, text, { source: "a test" }),
  onThreadSaved: () => {},
});
let pendingBody;
const server = createServer(async (req, res) => {
  const url = new URL(req.url, "http://localhost");
  try {
    const handlers = url.pathname.startsWith("/api/internal/") ? [internal()] : routes;
    const handled = await dispatchRoutes(handlers, { req, res, url, path: url.pathname, method: req.method, auth: { kind: "loopback" }, json, readBody });
    if (!handled) json(res, 404, { error: "passed on" });
  } catch (error) {
    json(res, 500, { error: String(error) });
  }
});
await new Promise((ready) => server.listen(0, "127.0.0.1", ready));
const base = `http://127.0.0.1:${server.address().port}`;
const call = async (method, path, body) => {
  const response = await fetch(base + path, { method, ...(body === undefined ? {} : { body: JSON.stringify(body) }) });
  return { status: response.status, answer: await response.json() };
};

/** Picks a journal row the way the replay does: newest first, by path and kind, the nth match. */
const pick = async (bot, which) => {
  await flushAllMemoryJournals();
  const { answer } = await call("GET", `/api/bots/${bot}/memory/journal?limit=200`);
  if (typeof which === "number") return answer.entries[which];
  return answer.entries.filter((row) => row.path === which.path && row.kind === which.kind && (which.again || row.via !== "revert"))[which.nth ?? 0];
};

const outcomes = [];
try {
  for (const [label, kind, ...rest] of STEPS) {
    let outcome;
    if (kind === "REVERT") {
      const [bot, which] = rest;
      const row = await pick(bot, which);
      outcome = { picked: row ? { path: row.path, kind: row.kind, via: row.via } : null, ...(await call("POST", `/api/bots/${bot}/memory/journal/${row.id}/revert`)) };
    } else if (kind === "LINK") {
      const [bot, path, target, targetPath] = rest;
      mkdirSync(join(workspaces, bot, "memory"), { recursive: true });
      symlinkSync(join(workspaces, target, targetPath), join(workspaces, bot, path));
      outcome = { done: true };
    } else if (kind === "LINKDIR") {
      const [bot, target] = rest;
      mkdirSync(join(workspaces, bot), { recursive: true });
      symlinkSync(join(workspaces, target, "memory"), join(workspaces, bot, "memory"));
      outcome = { done: true };
    } else if (kind === "LOG") {
      const [bot, body] = rest;
      logBot = bot;
      pendingBody = body;
      outcome = await call("POST", "/api/internal/memory/log", body);
      const day = outcome.answer.file;
      if (outcome.answer.ok) outcome.file = readFileSync(join(workspaces, bot, day), "utf8");
    } else if (kind === "RAW") {
      const [bot, path, text] = rest;
      writeFileSync(join(workspaces, bot, path), text);
      outcome = { done: true };
    } else if (kind === "TOUCH") {
      const [bot, times] = rest;
      for (const [path, ms] of times) utimesSync(join(workspaces, bot, path), ms / 1000, ms / 1000);
      outcome = { done: true };
    } else {
      const [path, body] = rest;
      await flushAllMemoryJournals();
      outcome = await call(kind, path, body);
    }
    outcomes.push({ label, step: [kind, ...rest], ...outcome });
  }
  assert.deepEqual(outcomes.filter((outcome) => outcome.status === 500), []);
  await flushAllMemoryJournals();
  const journal = (bot) => {
    try {
      return readFileSync(join(real, "memory-journal", `${bot}.ndjson`), "utf8").split("\n").filter(Boolean).map((line) => JSON.parse(line));
    } catch {
      return [];
    }
  };
  const files = {};
  for (const path of ["MEMORY.md", "memory/people.md", "memory/keys.md", "memory/log/2026-12-01.md", "memory/threads/t1.md"]) {
    try { files[path] = readFileSync(join(workspaces, "bot-a", path), "utf8"); } catch { files[path] = null; }
  }
  const text = JSON.stringify({ reference: "verification/upstream.lock", steps: STEPS.map(([label]) => label), outcomes, journal: { "bot-a": journal("bot-a"), "bot-b": journal("bot-b") }, files }, null, 1);
  process.stdout.write(`${text.replaceAll(real, "<root>").replaceAll(root, "<root>")}\n`);
} finally {
  server.close();
  rmSync(join(real, "workspaces"), { recursive: true, force: true });
}
void writeFileSync;
