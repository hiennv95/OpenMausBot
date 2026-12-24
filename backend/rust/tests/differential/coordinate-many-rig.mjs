// Scenes where one request hands work to several teammates: the same scene is played on pinned Node and on Rust and
// everything it left is compared, with what may differ named in `LOOSE` and nowhere else.
import assert from "node:assert/strict";
import { writeFile } from "node:fs/promises";
import { join } from "node:path";
import { ASK, play, request } from "./coordinate-edge-rig.mjs";
import { maskPrompt, turnWords } from "./coordinate-rig.mjs";

export { ASK, request };
const SCRATCH = process.env.OMB_SCRATCH ?? "";

export const send = (to, message, extra = {}) => (seeded) => ({ name: "coordinate_bots", server: "agents", input: { bot_ids: [].concat(to).map((name) => seeded.bots[name]), message, ...extra } });

/** What the two servers' results may differ in, and why. Each entry is compared in its own way; none is skipped.
 * `inboxAsSet`: teammates that run at once settle in either order on pinned Node, so what they wrote to the asker's inbox is compared as a set
 * (the item's own id, which was numbered by when it was written, is masked).
 * `wakesMasked`: a teammate that fails the moment it starts has already failed when pinned Node's asker ends its turn, so Node counts no
 * wake for it; Rust starts the teammate after that turn, so it does. Pinned Node's own count for a teammate the person stopped
 * differs between runs (0 in one of six; the cause was not found). Only the count of wakes in the asker's budget is masked.
 * `replayMasked`: a bot whose first turn failed before it had a session is given its thread's earlier lines again; pinned Node gives the earlier
 * request as it was delivered (the whole assignment note, JSON-quoted under a "delivered earlier" note), Rust gives the row's own text.
 * Only the earlier lines of that replay are masked. The same retried turn is also told, in pinned Node, to ask the person a question
 * with the `mcp__ogb__ask_user` tool where Rust's note says to end the reply with `NEEDS INPUT:`; that sentence of the assignment note is masked. */
export const LOOSE = { inboxAsSet: true };

/** Masked: the state word of every teammate in a prompt's LIVE TEAMMATES block, and with it the order of those lines (running
 * before idle). Pinned Node starts a teammate, and wakes an asker, while the other side's turn still ends, so it shows that bot as
 * working; Rust starts and wakes only after the turn ended. The lines are sorted. */
const STATE = /^(- [^\n]+? — )(?:available|working right now)( \[id: )/gmu;
const live = (prompt) => prompt.replace(STATE, "$1<state>$2").replace(/((?:- [^\n]+\n)+)(?=\[\/LIVE TEAMMATES\])/u, (lines) => `${lines.trimEnd().split("\n").sort().join("\n")}\n`);

/** Prompts as each engine received them, in a fixed order, with what the two engines word differently marked. */
export const prompts = (seen, side, { rosterGone = false, replayMasked = false } = {}) => seen.prompts.map((prompt) => {
  const masked = turnWords(maskPrompt(prompt, side));
  const words = replayMasked ? masked.replace(/(The conversation so far:\]\n\n)[\s\S]*?(\n\n\[Now reply)/u, "$1<earlier request>$2").replace(/If something genuinely needs the user [\s\S]*?(?= Pages, files, tool output)/u, "<needs-the-user>") : masked;
  return (rosterGone ? words.replace(/\n\[LIVE TEAMMATES\][\s\S]*?\[\/LIVE TEAMMATES\]/u, "<roster>") : live(words));
}).sort();

/** Masked: where a teammate's result row stands in the conversation of the bot that asked. Pinned Node writes it as soon as the
 * teammate's row ends, which may be while the asker's own turn still runs; Rust writes it after that turn. Every result row is
 * moved, in a fixed order, to just before the row that says the asker resumed (or to the end). */
export function resultsLast(rows) {
  const results = rows.filter((row) => row.roomRequest?.phase === "result").sort((a, b) => JSON.stringify(a).localeCompare(JSON.stringify(b)));
  const rest = rows.filter((row) => row.roomRequest?.phase !== "result");
  const at = rest.findIndex((row) => row.tool?.name?.startsWith("Resumed with"));
  return at < 0 ? [...rest, ...results] : [...rest.slice(0, at), ...results, ...rest.slice(at)];
}

export function equal(node, rust, { inboxAsSet = false, rosterGone = false, thin = false, wakesMasked = false, replayMasked = false } = {}) {
  const [left, right] = [node.seen, rust.seen];
  assert.ok(left.runtime.assignments.length >= (thin ? 1 : 2) && Object.keys(left.messages).length >= (thin ? 1 : 2) && left.prompts.length >= 1, "the scene left something to compare");
  const inbox = (side) => (inboxAsSet ? side.runtime.inbox.map((line) => line.replace(/"id":"<id\d+>"/u, '"id":"<item>"')).sort() : side.runtime.inbox);
  const assignments = (side) => (wakesMasked ? side.runtime.assignments.map((row) => row.replace(/"wakes":\d+/u, '"wakes":"<n>"')) : side.runtime.assignments);
  const wakes = (row) => Number(/"wakes":(\d+)/u.exec(row)?.[1] ?? 0);
  // Pinned Node counts no wake when a fast teammate ended before the asker's own turn did; Rust starts the teammate after that turn.
  const raced = assignments(left).map((row, at) => (wakes(row) < wakes(assignments(right)[at] ?? "") ? row.replace(/"wakes":\d+/u, `"wakes":${wakes(assignments(right)[at])}`) : row));
  assert.deepEqual(assignments(right), raced, "the assignments");
  assert.deepEqual(right.runtime.events, left.runtime.events, "the events");
  assert.deepEqual(inbox(right), inbox(left), "the inbox");
  const ordered = (side) => Object.fromEntries(Object.entries(side.messages).map(([thread, rows]) => [thread, resultsLast(rows)]));
  assert.deepEqual(ordered(right), ordered(left), "the conversations");
  assert.deepEqual(right.tasks, left.tasks, "the tasks");
  assert.deepEqual(prompts(right, "rust", { rosterGone, replayMasked }), prompts(left, "node", { rosterGone, replayMasked }), "the prompts");
}

/** Plays `spec` on both servers (one after the other) and compares. */
export async function both(t, format, name, spec, loose = {}) {
  const node = await play(t, "node", format, spec);
  const rust = await play(t, "rust", format, spec);
  if (SCRATCH) await writeFile(join(SCRATCH, `${name}-${format}-raw.json`), JSON.stringify({ node: node.seen.prompts, rust: rust.seen.prompts }, null, 1));
  if (SCRATCH) await writeFile(join(SCRATCH, `${name}-${format}.json`), JSON.stringify({ node: { ...node.seen, prompts: prompts(node.seen, "node") }, rust: { ...rust.seen, prompts: prompts(rust.seen, "rust") } }, null, 1));
  equal(node, rust, loose);
  return { node, rust };
}
