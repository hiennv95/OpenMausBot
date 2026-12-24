// What the tests of rooms a send makes, adds to or narrows share.
import assert from "node:assert/strict";
import { bot, user } from "./chat-merge-rig.mjs";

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
