// The asking side of the runtime record: a bot's turn hands work to a teammate, waits, and is woken by what comes back.
// The same scripted sequences run through pinned Node's coordinator and through the Rust record writer, and every row of
// runtime.db, every answer to a step and every read of a status is compared.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { test } from "node:test";
import { createInterface } from "node:readline";
import { DatabaseSync } from "node:sqlite";
import { join } from "node:path";
import { removeTempDir } from "../../../../server/testing/cleanup.ts";
import { ask, beginAsk, consistent, dump, end, engine, fresh, generate, playNode, playRust, release, rustRun, status, tick } from "./runtime-record-rig.mjs";

const STOPPED_AGAIN = "The person stopped this teammate's work on this request";
const stopBy = (thread, reason) => ({ op: "stop_requester", thread, ...(reason ? { reason } : {}) });
const ELAPSE = { op: "time", ms: 1000 };
const settleAll = [tick, tick, tick];

const SCENARIOS = {
  "a teammate answers and the asker is due to be woken": { ops: [beginAsk(), ask("c1"), end(), ...settleAll, status("R1"), status("c1")], show: ["completed: done", "woken", "resume"] },
  "the asker is due only when every teammate answered": { ops: [beginAsk(), ask("c1"), ask("c2", "bot-c"), end(), engine("c1", { hold: true }), tick, tick, status("R1"),
    release("c1"), ...settleAll, status("R1")], show: ["resume_due"] },
  "a teammate fails": { ops: [beginAsk(), ask("c1"), end(), engine("c1", { ok: false, text: "boom" }), ...settleAll, status("R1")], show: ["failed: provider_error", "resume"] },
  "a teammate stalls": { ops: [beginAsk(), ask("c1"), end(), engine("c1", { ok: false, stalled: true, text: "stuck" }), ...settleAll], show: ["failed: stalled"] },
  "a teammate's route closes before it starts": { ops: [beginAsk(), ask("c1"), end(), { op: "block", bot: "bot-b", reason: "closed" }, ...settleAll, status("c1")], show: ["refused", "failed: refused"] },
  "the route closes under a running teammate": { ops: [beginAsk(), ask("c1"), end(), engine("c1", { hold: true }), tick, { op: "block", bot: "bot-b" }, tick, release("c1"), ...settleAll], show: ["refused"] },
  "the asker ends before it asks: a late request is refused": { ops: [beginAsk(), end(), ask("late"), ...settleAll], show: [] },
  "a request from a turn that never began": { ops: [{ ...ask("c1"), generation: "nobody" }, tick], show: [] },
  "a request from another speaker's turn": { ops: [beginAsk(), { ...ask("c1"), source: { botId: "bot-c", threadId: "t-bot-c" } }, end(), tick], show: [] },
  "the person stops the asker's conversation": { ops: [beginAsk(), ask("c1"), ask("c2", "bot-c"), engine("c2", { hold: true }), tick, stopBy("t-bot-a"), ...settleAll, status("R1")], show: ["cancelled: stopped"] },
  "the person stops a conversation that is waiting on a running teammate": { ops: [beginAsk(), ask("c1"), end(), engine("c1", { hold: true }), tick, stopBy("t-bot-a"), ...settleAll], show: ["Stopped with the request it was for"] },
  "the same request is not handed out again after the person stopped it": { ops: [beginAsk(), ask("c1"), end(), engine("c1", { hold: true }), tick, stopBy("t-bot-a"), beginAsk("R2"), { ...ask("again"), generation: "R2" }, ...settleAll], show: ["Stopped by user"], says: [STOPPED_AGAIN] },
  "a stop is forgotten once the person asks again": { ops: [beginAsk(), ask("c1"), end(), engine("c1", { hold: true }), tick, stopBy("t-bot-a"), ELAPSE, beginAsk("R2"), { ...ask("again"), generation: "R2" }, ...settleAll], show: ["Stopped by user"] },
  "the stop stays against a request the person made before it": { ops: [beginAsk(), beginAsk("R2", "bot-c", "person", "ask bob to review it"), ask("c1"), end(), engine("c1", { hold: true }), tick, stopBy("t-bot-a"), { ...ask("again"), generation: "R2", source: { botId: "bot-c", threadId: "t-bot-c" } }, ...settleAll], show: [], says: [STOPPED_AGAIN] },
  "a request in other words is not the one the person stopped": { ops: [beginAsk(), ask("c1"), end(), engine("c1", { hold: true }), tick, stopBy("t-bot-a"), beginAsk("R2", "bot-a", "person", "ask carol instead"), { ...ask("again"), generation: "R2" }, ...settleAll], show: [] },
  "the system's own cut is not the person's stop": { ops: [beginAsk(), ask("c1"), end(), engine("c1", { hold: true }), tick, stopBy("t-bot-a", "The coordinated turn was cut"), beginAsk("R2"), { ...ask("again"), generation: "R2" }, ...settleAll], show: ["The coordinated turn was cut"] },
  "one teammate's work stopped by its id: the asker is still woken": { ops: [beginAsk(), ask("c1"), ask("c2", "bot-c"), end(), { op: "stop_handoff", alias: "c1" }, ...settleAll, status("R1")], show: ["Stopped by user"] },
  "a request stopped by its id is not sent again to the same bot": { ops: [beginAsk(), ask("c1"), { op: "stop_handoff", alias: "c1" }, ask("c1b", "bot-b", { text: "other words" }), ask("c1c", "bot-c", { text: "other words" }), end(), tick], show: [], says: [STOPPED_AGAIN] },
  "the person stops one teammate's thread": { ops: [beginAsk(), ask("c1"), end(), { op: "cancel_direct", thread: "w-bot-b", reason: "Stopped by the person" }, ...settleAll], show: ["Stopped by the person"] },
  "a stop of a handoff that already ended": { ops: [beginAsk(), ask("c1"), end(), ...settleAll, { op: "stop_handoff", alias: "c1" }, status("c1")], show: [] },
  "the same ask twice is one ask": { ops: [beginAsk(), ask("c1"), ask("again", "bot-b", { text: "ask c1" }), end(), ...settleAll], show: [] },
  "asking again after the answer is refused, and rework asks again": { ops: [beginAsk(), ask("c1"), engine("c1", { ok: true, text: "the answer" }), tick, tick, ask("more", "bot-b", { text: "and this" }),
    ask("again", "bot-b", { text: "ask c1" }), ask("redo", "bot-b", { text: "ask c1", rework: true }), end(), ...settleAll, status("R1")], show: ["completed: done"], says: ["This agent already completed your assignment"] },
  "rework after a failure": { ops: [beginAsk(), ask("c1"), engine("c1", { ok: false, text: "boom" }), tick, tick, ask("redo", "bot-b", { text: "ask c1", rework: true }), end(), ...settleAll], show: ["failed: provider_error"] },
  "rework of work still going is the same work": { ops: [beginAsk(), ask("c1"), ask("redo", "bot-b", { text: "ask c1", rework: true }), end(), ...settleAll], show: [] },
  "work for the asker's own ancestor": { ops: [beginAsk(), ask("c1"), engine("c1", { hold: true }), tick, { ...ask("up", "bot-a"), source: { botId: "bot-b", threadId: "w-bot-b" }, generation: "c1" }, end(), release("c1"), ...settleAll], show: [], says: ["Cannot assign work back to an ancestor"] },
  "a notice back to the asker is let through": { ops: [beginAsk(), ask("c1", "bot-b", { reply: "none", mode: "notify" }), engine("c1", { hold: true }), tick,
    { ...ask("back", "bot-a", { mode: "notify" }), source: { botId: "bot-b", threadId: "w-bot-b" }, target: { botId: "bot-a", threadId: "t-bot-a" }, generation: "c1" }, end(), release("c1"), ...settleAll], show: [] },
  "two bots asking each other in one conversation": { ops: [beginAsk(), ask("c1"), engine("c1", { hold: true }), tick,
    { ...ask("cross", "bot-a", { reply: "poll" }), source: { botId: "bot-b", threadId: "w-bot-b" }, generation: "c1", target: { botId: "bot-a", threadId: "t-bot-a" }, standing: true }, end(), release("c1"), ...settleAll], show: [], says: ["it handed you a request in this conversation"] },
  "two bots asking each other from different conversations": { ops: [beginAsk(), beginAsk("R2", "bot-b"), ask("c1"), end(),
    { ...ask("cross", "bot-a"), source: { botId: "bot-b", threadId: "t-bot-b" }, generation: "R2", target: { botId: "bot-a", threadId: "t-bot-a" } }, ...settleAll], show: [], says: ["that has not reached you yet"] },
  "two bots asking each other while the first is answering elsewhere": { ops: [beginAsk(), beginAsk("R2", "bot-b"), ask("c1"), engine("c1", { hold: true }), tick,
    { ...ask("cross", "bot-a"), source: { botId: "bot-b", threadId: "t-bot-b" }, generation: "R2", target: { botId: "bot-a", threadId: "t-bot-a" } }, end(), release("c1"), ...settleAll], show: [], says: ["you are answering it in another conversation now"] },
  "a thread of the asker's own bot": { ops: [beginAsk(), ask("own", "bot-a", { ownThread: true, reply: "resume" }), end(), ...settleAll], show: [] },
  "an own thread asked twice": { ops: [beginAsk(), ask("own", "bot-a", { ownThread: true }), ask("own2", "bot-a", { ownThread: true }), end(), ...settleAll], show: [] },
  "the host holds a teammate back": { ops: [beginAsk(), { op: "hold", bot: "bot-b", atOpen: 0, text: "bot-b is paused" }, ask("c1"), ask("c2", "bot-c"), end(), ...settleAll], show: [], says: ["bot-b is paused"] },
  "the host holds a teammate back once enough work is out": { ops: [beginAsk(), { op: "hold", bot: "bot-c", atOpen: 1, text: "too much is out" }, ask("c1"), ask("c2", "bot-c"), end(), ...settleAll], show: [] },
  "the hand-off is deeper than a request may go": { limits: { depth: 2 }, ops: [beginAsk(), ask("c1"), engine("c1", { hold: true }), tick,
    { ...ask("c2", "bot-c"), source: { botId: "bot-b", threadId: "w-bot-b" }, generation: "c1" }, engine("c2", { hold: true }), tick,
    { ...ask("c3", "bot-a"), source: { botId: "bot-c", threadId: "w-bot-c" }, generation: "c2", reply: "poll" }, end(), ...settleAll], show: [], says: ["Room handoff depth limit reached"] },
  "more hand-offs than a request may have since work last came back": { limits: { requests: 2 }, ops: [beginAsk(), ask("c1"), ask("c2", "bot-c"), ask("c3", "bot-b", { text: "third" }), end(), ...settleAll, status("R1")], show: ["requests: 2 since last progress"], says: ["limit of 2 hand-offs since any work last came back"] },
  "more turns than a request unattended may take": { limits: { totalExecutions: 2 }, ops: [beginAsk("R1", "bot-a", "outside"), ask("c1"), tick, tick, ask("c2", "bot-c"), ask("c3", "bot-b", { text: "third" }), end(), ...settleAll, status("R1")], show: ["turns: 2 in all"], says: ["has started 2 turns in all"] },
  "the budget of turns ends work that was queued": { limits: { totalExecutions: 2 }, ops: [beginAsk("R1", "bot-a", "outside"), ask("c1"), ask("c2", "bot-c"), end(), ...settleAll, status("R1")], show: ["turns in all, the most one request may take"] },
  "too many turns without progress": { limits: { executions: 1 }, ops: [beginAsk(), ask("c1"), ask("c2", "bot-c"), end(), ...settleAll], show: ["turns without progress"] },
  "hand-offs failing in a row end an unattended request": { limits: { failedInARow: 2 }, ops: [beginAsk("R1", "bot-a", "outside"), ask("c1"), ask("c2", "bot-c"), ask("c3", "bot-b", { text: "third" }),
    end(), engine("c1", { ok: false, text: "one broke" }), engine("c2", { ok: false, text: "two broke" }), ...settleAll, status("R1")], show: ["hand-offs in a row failed"] },
  "too many wakes without progress": { limits: { wakes: 1 }, ops: [beginAsk("R1", "bot-a", "outside"), ask("c1"), ask("c2", "bot-c"), end(), engine("c1", { ok: false, text: "one broke" }), engine("c2", { ok: false, text: "two broke" }), ...settleAll, status("R1")], show: ["wakes: 2"] },
  "a notice is not waited on": { ops: [beginAsk(), ask("c1", "bot-b", { mode: "notify" }), end(), ...settleAll, status("R1")], show: ["completed: done"] },
  "a consult is waited on": { ops: [beginAsk(), ask("c1", "bot-b", { mode: "consult" }), end(), ...settleAll, status("R1")], show: ["resume"] },
  "a request whose reply is a poll": { ops: [beginAsk(), ask("c1", "bot-b", { reply: "poll" }), end(), ...settleAll, status("R1")], show: [] },
  "a teammate asked from a teammate's own turn": { ops: [beginAsk(), ask("c1"), engine("c1", { hold: true }), tick,
    { ...ask("c2", "bot-c"), source: { botId: "bot-b", threadId: "w-bot-b" }, generation: "c1" }, end(), release("c1", { ok: true, text: "waiting on c" }), ...settleAll, status("c1"), status("R1")], show: ["waiting"] },
  "two requests for one conversation take turns": { ops: [beginAsk(), ask("c1"), ask("c2", "bot-b", { text: "second" }), end(), engine("c1", { hold: true }), ...settleAll, release("c1"), ...settleAll], show: ["an earlier turn in its conversation is running"] },
  "status of an id nobody has": { ops: [status("nothing")], show: [] },
  "a request from an outside place's turn": { ops: [beginAsk("R1", "bot-a", "outside"), ask("c1"), end(), ...settleAll, status("R1")], show: [] },
  "level is carried as it was asked": { ops: [beginAsk(), ask("c1", "bot-b", { level: "edits" }), end(), ...settleAll, status("c1")], show: [] },
  "a goal run begun the same way twice": { ops: [beginAsk(), beginAsk(), ask("c1"), end(), end(), ...settleAll], show: [] },
};

for (const [name, { ops, limits, show, says = [] }] of Object.entries(SCENARIOS)) {
  test(`Rust writes the rows the pinned asking side writes: ${name}`, async (t) => {
    const [theirs, ours] = [await fresh(), await fresh()];
    t.after(() => Promise.all([removeTempDir(theirs), removeTempDir(ours)]));
    const setup = limits ? { limits } : {};
    const nodePlayed = await playNode(theirs, ops, {}, setup);
    const rustPlayed = await playRust(ours, ops, {}, setup);
    const expected = dump(theirs, nodePlayed);
    for (const phrase of show) assert.ok(expected.events.some((row) => row.includes(phrase)), `the scenario must reach "${phrase}"`);
    for (const phrase of says) assert.ok(expected.results.some((one) => one.error?.includes(phrase)), `the scenario must be refused with "${phrase}"`);
    assert.deepEqual(dump(ours, rustPlayed), expected);
  });
}

test("what a refusal says is what pinned Node says, word for word", async (t) => {
  const [theirs, ours] = [await fresh(), await fresh()];
  t.after(() => Promise.all([removeTempDir(theirs), removeTempDir(ours)]));
  const ops = [beginAsk("R1", "bot-a", "outside"), beginAsk("R2", "bot-b"), ask("c1"), ask("up", "bot-a", { source: { botId: "bot-b", threadId: "w-bot-b" }, generation: "c1" }),
    { ...ask("late"), generation: "nobody" }, { ...ask("alien"), source: { botId: "bot-c", threadId: "t-bot-c" } },
    { op: "hold", bot: "bot-c", atOpen: 0, text: "bot-c is paused" }, ask("held", "bot-c"), ask("c1again", "bot-b", { text: "ask c1" }),
    { ...ask("cross", "bot-a"), source: { botId: "bot-b", threadId: "t-bot-b" }, generation: "R2" }, end(), ask("after", "bot-b", { text: "after the end" })];
  const nodePlayed = await playNode(theirs, ops);
  const rustPlayed = await playRust(ours, ops);
  assert.deepEqual(dump(ours, rustPlayed).results, dump(theirs, nodePlayed).results);
  const said = nodePlayed.results.filter((one) => !one.ok).map((one) => one.error);
  assert.ok(said.length >= 5, `the sequence must be refused at least five ways, not ${said.length}: ${JSON.stringify(said)}`);
});

const SEED = Number(process.env.OMB_SEED ?? 20261223);
const SEQUENCES = Number(process.env.OMB_SEQUENCES ?? 120);
console.log(`runtime-coordinator random sequences: seed ${SEED}, ${SEQUENCES} sequences (OMB_SEED and OMB_SEQUENCES change them)`);

test(`generated sequences leave the same rows in Rust and in pinned Node (seed ${SEED})`, async (t) => {
  let compared = 0;
  const reached = new Map();
  for (let index = 0; index < SEQUENCES; index += 1) {
    const seed = SEED + index;
    const { ops, limits } = generate(seed);
    const [theirs, ours] = [await fresh(), await fresh()];
    try {
      const nodePlayed = await playNode(theirs, ops, {}, { limits });
      const rustPlayed = await playRust(ours, ops, {}, { limits });
      const expected = dump(theirs, nodePlayed);
      const actual = dump(ours, rustPlayed);
      for (const row of expected.events) reached.set(row.match(/"kind":"([a-z_]+)"/u)?.[1], true);
      for (const result of expected.results) reached.set(result.ok ? (result.duplicate ? "duplicate" : "enqueued") : `refused: ${result.error.slice(0, 40)}`, true);
      try { assert.deepEqual(actual, expected); } catch (error) {
        console.log(`sequence seed ${seed} (index ${index}, base ${SEED}) differs from pinned Node: ${JSON.stringify({ ops, limits })}`);
        throw error;
      }
      compared += 1;
    } finally { await Promise.all([removeTempDir(theirs), removeTempDir(ours)]); }
  }
  console.log(`runtime-coordinator random sequences: ${compared} compared; reached ${[...reached.keys()].sort().join(" | ")}`);
  assert.equal(compared, SEQUENCES);
  t.diagnostic(`reached ${reached.size} kinds of event and answer`);
  for (const kind of ["resume_due", "refused", "woken", "cancelled", "budget"]) assert.ok(reached.has(kind), `the generated sequences never reached ${kind}`);
});

test("a restart ends every live row with its reason and resumes nothing; Node opens what is left", async (t) => {
  const dir = await fresh();
  t.after(() => removeTempDir(dir));
  const ops = [beginAsk(), ask("c1"), ask("c2", "bot-c"), beginAsk("R2", "bot-b"), end(), engine("c1", { hold: true }), engine("c2", { hold: true }), tick, { op: "restart", reason: "OpenMausBot restarted" }];
  const { aliases } = await playRust(dir, ops);
  const db = new DatabaseSync(join(dir, "runtime.db"), { readOnly: true });
  const rows = db.prepare("SELECT id, status, json FROM assignments").all().map((row) => ({ id: row.id, status: row.status, ...JSON.parse(row.json) }));
  db.close();
  assert.equal(rows.length, 4);
  for (const row of rows) {
    assert.equal(row.status, "failed", `${row.id} ended ${row.status}`);
    assert.equal(row.outcome, "interrupted");
    assert.ok(row.outcomeDetail?.includes("OpenMausBot restarted") || row.outcomeDetail === "Stopped with the request it was for", `${row.id}: ${row.outcomeDetail}`);
    assert.ok(row.finishedAt && row.reportedAt, `${row.id} was not finished and reported`);
  }
  consistent(dir);
  const ended = dump(dir, { aliases });
  const settled = await playNode(dir, [tick, tick], aliases);
  assert.deepEqual(dump(dir, { aliases: settled.aliases }), ended, "Node found nothing to resume or change in rows that ended");
});

test("an ended store is the same whichever writer reads it back", async (t) => {
  const [theirs, ours] = [await fresh(), await fresh()];
  t.after(() => Promise.all([removeTempDir(theirs), removeTempDir(ours)]));
  const ops = [beginAsk(), ask("c1"), end(), tick, engine("c1", { ok: true, text: "fine" }), tick, tick, status("R1"), status("c1")];
  const nodePlayed = await playNode(theirs, ops);
  const rustPlayed = await playRust(ours, ops);
  assert.deepEqual(dump(ours, rustPlayed).reads, dump(theirs, nodePlayed).reads);
  const [asker] = dump(theirs, nodePlayed).reads;
  assert.equal(asker.status.assignment.status, "resume");
  assert.equal(asker.status.children.length, 1);
  assert.ok(asker.status.inbox.length >= 1, "the reader shows what woke the asker");
});

/** Plays `ops` in the Rust writer, which stops before step `after` and waits; the test kills it without warning. */
async function killedAfter(dir, ops, after) {
  const [program, args] = await rustRun(dir, ops, {}, {}, ["--stop-after", String(after)]);
  const child = spawn(program, args, { stdio: ["pipe", "pipe", "inherit"] });
  const lines = createInterface({ input: child.stdout });
  let aliases;
  for await (const line of lines) if (line.startsWith("paused ")) { aliases = JSON.parse(line.slice(7)); break; }
  child.kill("SIGKILL");
  const [code, signal] = await once(child, "exit");
  assert.equal(signal, "SIGKILL", `the writer was meant to be killed, exit ${code}`);
  return aliases;
}

test("kill -9 between any two steps leaves a store both writers read as pinned Node left it after those steps", async (t) => {
  const { ops, limits } = generate(SEED, 24);
  const dirs = [];
  t.after(() => Promise.all(dirs.map(removeTempDir)));
  for (let after = 1; after < ops.length; after += 3) {
    const [killed, whole] = [await fresh(), await fresh()];
    dirs.push(killed, whole);
    const aliases = await killedAfter(killed, ops, after);
    const prefix = await playNode(whole, ops.slice(0, after), {}, { limits });
    const rows = consistent(killed);
    const expected = { ...dump(whole, prefix), results: [], reads: [] };
    const found = { ...dump(killed, { aliases }), results: [], reads: [] };
    assert.deepEqual(found.assignments.length, rows);
    assert.deepEqual(found.events, expected.events, `killed after step ${after}`);
    assert.deepEqual(found.inbox, expected.inbox, `killed after step ${after}`);
    const reopened = await playRust(killed, [], {});
    assert.deepEqual(reopened.results, []);
    await playNode(killed, [status("R1")], {});
    consistent(killed);
  }
});

test("kill -9 in the middle of a long run leaves a store both writers open", async (t) => {
  const { ops, limits } = generate(SEED + 7, 400);
  const dirs = [];
  t.after(() => Promise.all(dirs.map(removeTempDir)));
  let killedMid = 0;
  for (const after of [5, 20, 60, 120, 200]) {
    const dir = await fresh();
    dirs.push(dir);
    const [program, args] = await rustRun(dir, ops, {}, { limits });
    const child = spawn(program, args, { stdio: ["ignore", "pipe", "inherit"] });
    let seen = 0;
    for await (const line of createInterface({ input: child.stdout })) if (line.startsWith("done ") && (seen += 1) >= after) break;
    child.kill("SIGKILL");
    const [, signal] = await once(child, "exit");
    if (signal === "SIGKILL") killedMid += 1;
    consistent(dir);
    await playRust(dir, [], {});
    await playNode(dir, [status("R1")], {});
    consistent(dir);
  }
  assert.ok(killedMid >= 1, "no run was still going when it was killed");
});
