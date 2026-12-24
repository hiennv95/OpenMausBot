// What the tests of a send's chat writes share: a seeded pair of servers, a send, and everything a comparison reads.
import { readFileSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { join } from "node:path";
import { OWNER, dirless, fetchBoth, same } from "./cloud-send-callers.mjs";

export const arrange = `
  const main = store.bot(bots.one).threadId;
  store.appendMessage(main, { role: "user", kind: "text", text: "main 0", at: 1000 });
  store.appendMessage(main, { role: "bot", kind: "text", text: "main 1", at: 2000 });
  store.appendMessage(main, { role: "user", kind: "text", text: "main 2", at: 3000 });
  const side = store.createTask(bots.one, "side");
  store.appendMessage(side.threadId, { role: "user", kind: "text", text: "side 0", at: 1500 });
  store.appendMessage(side.threadId, { role: "bot", kind: "text", text: "side 1", at: 2500 });
  const other = store.createTask(bots.two, "other");
  store.appendMessage(other.threadId, { role: "user", kind: "text", text: "other 0", at: 1700 });
`;
export const NAMES = ["one", "two"];
export const CHATS = "/api/cloud-send/chats";
export const send = (dataDir, list) => ({ v: 1, dataDir, conversations: list });
export const post = (found, caller, body, path = CHATS) => fetchBoth(found, caller, "POST", path, typeof body === "string" ? body : JSON.stringify(body));
export const answered = (one) => ({ status: one.status, body: JSON.parse(one.bytes.toString()) });
export const user = (id, at, parentId, extra = {}) => ({ id, at, role: "user", kind: "text", text: `line ${id}`, parentId, ...extra });
export const bot = (id, at, parentId, extra = {}) => ({ id, at, role: "bot", kind: "text", text: `answer ${id}`, parentId, ...extra });

export const dump = (side) => {
  const db = new DatabaseSync(join(side.dir, "messages.db"), { readOnly: true });
  try {
    return {
      rows: db.prepare("SELECT rowid, thread_id, id, at, role, kind, text, json, search_text FROM messages ORDER BY rowid").all().map((row) => ({ ...row })),
      leaves: db.prepare("SELECT * FROM thread_state ORDER BY thread_id").all().map((row) => ({ ...row })),
    };
  } finally { db.close(); }
};

/** The records as the folder holds them: bots.json, and on format 3 each bot's rows with their order numbers.
 * `mainThreadKept` is left out: Node's first save writes the one it works out at boot for every bot, Rust's only for the bot it saves. */
export const registry = (side, format) => {
  const bots = JSON.parse(readFileSync(join(side.dir, "bots.json"), "utf8")).map(({ mainThreadKept: _kept, ...bot }) => bot);
  const groups = JSON.parse(readFileSync(join(side.dir, "groups.json"), "utf8")).map(({ threadsIn: _marker, ...group }) => group);
  if (format !== 3) return { bots, groups };
  const db = new DatabaseSync(join(side.dir, "registry.db"), { readOnly: true });
  try {
    return { bots: bots.map(({ threadsIn: _marker, ...bot }) => bot), groups,
      threads: db.prepare("SELECT thread_id, owner_kind, owner_id, seq, record FROM threads WHERE deleted_at IS NULL ORDER BY owner_kind, owner_id, seq").all().map((row) => ({ ...row, record: JSON.parse(row.record) })) };
  } finally { db.close(); }
};

export const state = async (found, i, format) => {
  const { cursor: _cursor, ...bots } = (await found.ask(found.sides[i], i, OWNER, "GET", "/api/bots?messages=0")).body;
  return dirless(found.sides[i], { db: dump(found.sides[i]), registry: registry(found.sides[i], format), bots, chats: (await found.ask(found.sides[i], i, OWNER, "GET", CHATS)).body });
};
export const rowsOf = async (found, i, thread) => dirless(found.sides[i], (await found.ask(found.sides[i], i, OWNER, "GET", `/api/threads/${thread}/messages`)).body);

/** Every conversation this fixture lists, as a sender would send it whole, its folder written <dir>. */
export async function conversations(found) {
  const listed = (await same(found, OWNER, "GET", CHATS)).body;
  const out = [];
  for (const head of listed.conversations) {
    const page = (await same(found, OWNER, "GET", `${CHATS}/rows?thread=${head.threadId}&after=0`)).body;
    out.push({ ...(page.bot ? { bot: page.bot } : { room: page.room, roomInfo: page.roomInfo }), threadId: page.threadId, task: page.task, rows: page.rows, leaf: page.leaf, sent: true });
  }
  return { dataDir: listed.dataDir, list: out };
}

const quiet = (frame) => !["hello", "ping"].includes(frame.kind);
/** What open apps are told while `run` goes on: each server's frames after its last `bot` frame arrives. */
export async function frames(found, run, until = (frame) => frame.kind === "bot") {
  const streams = found.live.live.streams;
  for (const stream of streams) stream.frames.length = 0;
  const result = await run();
  if (until) await Promise.all(streams.map((stream) => stream.until(until, 10_000)));
  return { result, frames: streams.map((stream, i) => dirless(found.sides[i], stream.frames.filter(quiet).map(({ seq: _seq, ...frame }) => frame))) };
}

/** As `frames`, for a run whose answer says how many `group` or `bot` frames follow: each server's stream is waited on for that many. */
export async function framesCounted(found, run, count) {
  const streams = found.live.live.streams;
  for (const stream of streams) stream.frames.length = 0;
  const result = await run();
  const want = count(result);
  if (want > 0) {
    await Promise.all(streams.map((stream) => {
      let seen = 0;
      return stream.until((frame) => ["group", "bot"].includes(frame.kind) && ++seen >= want, 10_000);
    }));
  }
  return { result, frames: streams.map((stream, i) => dirless(found.sides[i], stream.frames.filter(quiet).map(({ seq: _seq, ...frame }) => frame))) };
}
