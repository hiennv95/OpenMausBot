import { mkdir, writeFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { callers, view, whole } from "./cloud-send-callers.mjs";

export const NAMES = ["one", "two", "three", "four", "five", "six", "seven"];

/** Bots that differ in every part a move compares: all fields set, a picture, a greeting only, a room, gone to My Cloud, back from it. */
export const arrange = `
  const { mkdirSync, writeFileSync } = await import("node:fs");
  const { join } = await import("node:path");
  const root = process.env.OMB_DATA_DIR;
  mkdirSync(join(root, "attachments"), { recursive: true });
  writeFileSync(join(root, "attachments", "face-1.png"), Buffer.from("not really a png, but bytes"));
  store.patchBot(bots.one, {
    title: "Writer", description: "Writes things", soul: "  Be kind.\\nUse tools. é 😀  ", color: "#aabbcc", mascotExpression: "happy", mascotBody: "round", avatarCrop: "circle",
    avatarZoom: 1.25, avatarFocusX: 0.000001, avatarFocusY: 1e-7, approvalMode: "ask", alwaysAllow: ["Read", "Grep"], speakReplies: true, replyStyle: "short", voice: "alloy",
    voiceNotes: "calm", browser: true, outbound: "ask", xResearch: false, mcpServers: ["fs"], memoryEnabled: true, memoryUpkeep: "weekly", memoryLearnAboutMe: false,
    section: "Sales", notifications: false, parkDirectMessages: true, helperModel: { instanceId: "claude", model: "claude-sonnet-5" }, cacheKeepWarm: true, recordBrowserSteps: false,
    hidden: true, pinned: true, managedSections: ["Sales", "Ops"], fallback: [{ instanceId: "claude", model: "claude-sonnet-5" }], projects: [{ id: "proj-1", name: "Launch", emoji: "x" }],
    playbooks: [{ key: "k", name: "n", summary: "s", triggers: ["t"], instructions: "i" }], assignedSkills: ["a-skill"], avatarUrl: "/api/attachments/face-1.png",
  });
  store.patchBot(bots.two, { avatarUrl: "/api/attachments/missing-2.png", title: "", description: "", soul: "", alwaysAllow: [], mcpServers: [], toolScope: {}, section: "", notifications: true });
  store.patchBot(bots.three, { avatarUrl: "/api/attachments/face-3.jpeg", welcomed: true });
  for (const name of ["three", "four", "five", "six", "seven"]) store.appendMessage(store.bot(bots[name]).threadId, { role: "bot", kind: "text", text: "Hi, I am " + name + ".", at: 1000 });
  store.createGroup("Crew", [bots.seven, bots.two]);
  store.createGroup("Duo", [bots.one, bots.two], true);
  store.createGroup("Quiet", [bots.two]);
  const side = store.createTask(bots.one, "side");
  store.appendMessage(side.threadId, { role: "user", kind: "text", text: "in a thread", at: 2000 });
  store.appendMessage(store.bot(bots.one).threadId, { role: "user", kind: "text", text: "hello", at: 3000 });
  store.patchBot(bots.five, { movedTo: { state: "moved", to: { id: "my-cloud", name: "My Cloud" }, at: 1 } });
  store.patchBot(bots.six, { movedTo: { state: "moved", to: { id: "my-cloud", name: "My Cloud" }, at: 1, back: true } });
  mkdirSync(join(root, "workspaces", bots.one, "notes"), { recursive: true });
  writeFileSync(join(root, "workspaces", bots.one, "notes", "a.txt"), "hello");
  writeFileSync(join(root, "workspaces", bots.one, "b.md"), "# b");
  mkdirSync(join(root, "task-workspaces", bots.one), { recursive: true });
  writeFileSync(join(root, "task-workspaces", bots.one, "t.txt"), "task");
  mkdirSync(join(root, "workspaces", bots.four), { recursive: true });
  writeFileSync(join(root, "workspaces", bots.four, "c.txt"), "four");
`;

const opened = (side) => new DatabaseSync(join(side.dir, "messages.db"));

/** Rows stored after the servers started: a row that names stored attachments, by the path each side holds them at. */
export async function insertRows(found, thread, rows) {
  const text = "INSERT INTO messages (thread_id, id, at, role, kind, text, json, search_text) VALUES (?, ?, ?, ?, ?, ?, ?, ?)";
  const dirs = await Promise.all(found.sides.map(async (side, i) => (await found.ask(side, i, "owner", "GET", "/api/cloud-send/chats")).body.dataDir));
  for (const [index, side] of found.sides.entries()) {
    const db = opened(side);
    try {
      for (const row of rows) {
        const shown = (value) => value.replaceAll("__DIR__", dirs[index]);
        const message = { id: row.id, at: row.at, role: row.role ?? "user", kind: "text", text: shown(row.text), ...(row.parentId === undefined ? {} : { parentId: row.parentId }),
          ...(row.attachments ? { attachments: row.attachments.map((entry) => ({ ...entry, path: shown(entry.path) })) } : {}) };
        db.prepare(text).run(thread, row.id, row.at, message.role, "text", message.text, JSON.stringify(message), "");
      }
    } finally { db.close(); }
  }
}

export async function put(found, path, content) {
  for (const side of found.sides) {
    await mkdir(dirname(join(side.dir, path)), { recursive: true });
    await writeFile(join(side.dir, path), content);
  }
}

export const start = (t, format, config = () => ({}), more = {}) => callers(t, format, { names: NAMES, arrange, config, ...more });

/** An answer compared whole: status, the headers a client acts on, and the body. */
export { view, whole };

/** Where two answers first differ, as a path with both values: the failure of a deepEqual hides what is inside a list. */
export function firstDiff(got, want, path = "") {
  if (JSON.stringify(got) === JSON.stringify(want)) return null;
  if (got && want && typeof got === "object" && typeof want === "object") {
    for (const key of new Set([...Object.keys(got), ...Object.keys(want)])) {
      const inner = firstDiff(got[key], want[key], `${path}/${key}`);
      if (inner) return inner;
    }
  }
  return `${path}: Rust ${JSON.stringify(got)?.slice(0, 300)} / Node ${JSON.stringify(want)?.slice(0, 300)}`;
}
