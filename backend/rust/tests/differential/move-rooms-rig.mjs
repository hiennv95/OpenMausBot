// What the tests of rooms a send makes, adds to or narrows share.
import assert from "node:assert/strict";
import { once } from "node:events";
import { realpathSync } from "node:fs";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { OWNER, pair, view } from "./cloud-send-callers.mjs";
import { answered, bot, conversations, post, send, state, user } from "./chat-merge-rig.mjs";

export const FUTURE = 1_950_000_000_000;
export const room = (n) => `room-made-${n}`;
export const thread = (n) => `thread-made-${n}`;

/** Rows as a sender sends a conversation: a line and its answer, all after the present. */
export const lines = (n, extra = {}) => [user(`${n}-1`, FUTURE + 1, null), bot(`${n}-2`, FUTURE + 2, `${n}-1`, extra)];

/** A conversation of a room, as the sender sends it. */
export const entry = (ids, n, over = {}) => {
  const rows = over.rows ?? lines(n);
  return { room: room(n), roomInfo: { name: `Made ${n}`, memberIds: [...ids, "ghost"], bulletin: "Be kind", defaultResponder: { kind: "member", botId: ids[1] }, section: "Ops", setupCompletedAt: 3, ...over.info },
    threadId: thread(n), task: { threadId: thread(n), title: `First ${n}`, createdAt: 1000, ...over.task }, rows, leaf: rows.at(-1)?.id ?? null, sent: false, ...over.entry };
};

/** The person key each server gives the phone's session differs; the rule that makes it does not. */
export const unkeyed = (value) => JSON.parse(JSON.stringify(value).replace(/p_[\w-]{22}/g, "<owner>"));

/** Each side's own clock reading, which pinned Node takes with Date.now() when it makes a room: the room's `createdAt`, `setupCompletedAt`
 * when it is marked set up, and the `createdAt` and `updatedAt` of its first task while they are still that reading (a sent task brings
 * its own `createdAt`, and rows after the present move `updatedAt`). Each is checked to be a time since the test began and replaced;
 * every other field is compared as it is. `clocks` holds each made room's reading, so its tasks' rows are masked by it. */
export function unclock(value, start, clocks, clock = null) {
  if (Array.isArray(value)) return value.map((one) => unclock(one, start, clocks, clock));
  if (!value || typeof value !== "object") return value;
  const made = Array.isArray(value.memberIds) && value.defaultResponder !== undefined && "createdAt" in value && value.id?.startsWith("room-made-");
  if (made) {
    assert.ok(value.createdAt >= start && value.createdAt <= Date.now(), `a room's createdAt is the time it was made: ${value.createdAt}`);
    if (value.setupCompletedAt !== null && value.setupCompletedAt !== undefined) assert.equal(value.setupCompletedAt, value.createdAt, "set up when made");
    clocks.set(value.id, value.createdAt);
  }
  const reading = made ? value.createdAt : value.owner_kind === "group" && clocks.has(value.owner_id) ? clocks.get(value.owner_id) : clock;
  return Object.fromEntries(Object.entries(value).map(([key, inner]) => {
    if (made && (key === "createdAt" || (key === "setupCompletedAt" && inner !== null))) return [key, "<now>"];
    if (!made && reading !== null && ["createdAt", "updatedAt"].includes(key) && inner === reading) return [key, "<now>"];
    return [key, unclock(inner, start, clocks, reading)];
  }));
}

async function reopened(found, how) {
  await how();
  found.sides[0] = found.live.live.node;
  found.sides[1] = found.live.live.rust;
  for (const [i, side] of found.sides.entries()) found.admin[i] = await pair(side, found.live.owner, ["admin", "client"]);
}

/** Rows of a send, 30 and then 1000 of 2 KB, stay whole after a restart, a `kill -9` while they go in and each server opening the other's
 * folder; a send again adds nothing. `tag(name)` is the line of a row's text that names a path of the sender's folder. */
export async function keptWhole(found, format, source, tag) {
  const f = found.live;
  const { list } = await conversations(found);
  const side = list.find((entry) => entry.rows.some((row) => row.text === "side 0"));
  const rowsOf = (count, label) => {
    let parent = side.leaf;
    return Array.from({ length: count }, (_, k) => {
      const row = user(`${label}-${k}`, 60_000 + k, parent, { text: `intro ${k}\n\n${tag(`${label}-${k}`)}\n\n${"x".repeat(label === "big" ? 2000 : 1)}` });
      parent = row.id;
      return row;
    });
  };
  const body = (rows) => send(source, [{ ...side, rows, leaf: rows.at(-1).id, sent: false }]);
  // A server opens a copy of its folder at some starts, so rows it wrote before name the folder it had then.
  const earlier = [];
  const old = (value) => JSON.parse(earlier.reduce((text, dir) => text.split(dir).join("<dir>"), JSON.stringify(value)));
  const held = async (label) => {
    const [node, rust] = [await state(found, 0, format), await state(found, 1, format)];
    for (const part of ["db", "registry", "bots"]) assert.deepEqual(old(rust[part]), old(node[part]), `${label}: ${part}`);
  };
  const leaving = () => earlier.push(...found.sides.flatMap((side) => [realpathSync(side.dir), side.dir]));
  const small = body(rowsOf(30, "small"));
  const [theirs, ours] = await post(found, OWNER, small);
  assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs));
  assert.equal(answered(theirs).body.messages, 30);
  await held("after the send");
  const again = await post(found, OWNER, small);
  assert.deepEqual(view(found.sides[1], again[1]), view(found.sides[0], again[0]));
  assert.equal(answered(again[0]).body.messages, 0, "sent again adds nothing");
  leaving();
  await reopened(found, () => f.reboot());
  await held("after a restart");

  const big = body(rowsOf(1000, "big"));
  const count = () => {
    const db = new DatabaseSync(join(found.sides[1].dir, "messages.db"), { readOnly: true });
    try { return db.prepare("SELECT count(*) AS n FROM messages WHERE id LIKE 'big-%'").get().n; } finally { db.close(); }
  };
  const sending = post(found, OWNER, big).catch(() => null);
  const deadline = Date.now() + 30_000;
  while (count() === 0) {
    assert.ok(Date.now() < deadline, "no row was added");
    await new Promise((resolve) => setImmediate(resolve));
  }
  leaving();
  await reopened(found, async () => {
    f.live.rust.child.kill("SIGKILL");
    await once(f.live.rust.child, "exit");
    await sending;
    f.live.rust.lines.close();
    f.live.rust = await f.startRust(f.live.rust.dir);
  });
  assert.ok([0, 1000].includes(count()), `whole or nothing, not ${count()}`);
  const [a, b] = await post(found, OWNER, big);
  assert.deepEqual([a.status, b.status], [200, 200]);
  await held("after the kill and the send again");
  leaving();
  await reopened(found, () => f.cross());
  await held("each on the other's folder");
  const last = await post(found, OWNER, big);
  assert.equal(answered(last[0]).body.messages, 0);
  assert.equal(answered(last[1]).body.messages, 0, "sent again after crossing adds nothing");
}
