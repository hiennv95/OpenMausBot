// What the hand-off run left without a test: a stop that arrives as the turn starts, a bot held by a move, the desktop's
// word on which places may run commands (an over-long or unreadable line, a grant taken back while work waits, and what
// the pinned desktop code really sends). Rust against pinned Node where Node does the same. Run through
// verification/with-upstream.mjs.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import test from "node:test";
import { DatabaseSync } from "node:sqlite";
import { importUpstream } from "../../../../verification/upstream-source.mjs";
import { createLinkCommandsFact } from "../../../../electron/link-commands-fact.mjs";
import { HANDOFF, HELLO, LAPTOP, grant, jsonHeaders, pairAs, peerKey, request, startPlace, syncOf, waitFor } from "./handoff-run-rig.mjs";

const SKIP = process.platform === "win32";
const ACME = { id: "team-acme", name: "Acme" };
const REFUSED = /can't work on this computer without running commands/;

/** A place that asks `place` as `computer`, of `kind`, let run commands here only when the test says so. */
async function dialerOf(place, computer = LAPTOP, kind = "computer") {
  const paired = await pairAs(place, computer, kind);
  const got = [];
  let ack = 0;
  const sync = async (frames = [], extra = {}) => {
    const answer = await syncOf(place.url, paired.token, { ack, frames, wait: 0, ...extra });
    for (const one of answer.body?.frames ?? []) { got.push(one.frame); ack = one.seq; }
    return answer;
  };
  const until = async (match, timeout = 30_000) => {
    await waitFor(async () => { await sync([], { wait: 500 }); return got.some(match); }, timeout);
    return got.find(match);
  };
  await sync([HELLO(computer)], { fresh: true });
  return { paired, got, sync, until };
}

const turns = async (place) => (await readFile(join(place.root, "prompts.jsonl"), "utf8").catch(() => "")).split("\n").filter(Boolean).length;
const runtime = (place, sql) => {
  const db = new DatabaseSync(join(place.dir, "runtime.db"), { readOnly: true });
  try { return db.prepare(sql).all().map((row) => ({ ...row })); } finally { db.close(); }
};
const result = (id) => (frame) => frame.t === "result" && frame.id === id;
const shape = ({ ok, outcome }) => ({ ok, outcome });
const rows = (place) => runtime(place, "SELECT status, json_extract(json, '$.outcome') AS outcome FROM assignments ORDER BY (parent_id IS NOT NULL), created_at");
const live = (place) => runtime(place, "SELECT status FROM assignments WHERE status NOT IN ('completed','failed','cancelled')");
const busy = async (place, bot = "walk") => (await request(place.url, "/api/bots?messages=0", { headers: place.desk })).body.bots.find((one) => one.id === place.bot(bot)).tasks.some((task) => task.busy === true);

let probes = 0;
/** One more hand-off to `bot` from `far`: whether this place took it (a turn ran) or said it cannot. */
async function probe(far, place, bot = "cloud") {
  const id = `probe-${++probes}`;
  await far.sync([HANDOFF(id, place.bot(bot))]);
  const answer = await far.until(result(id));
  return REFUSED.test(answer.text) ? "refused" : answer.ok ? "taken" : `failed: ${answer.text}`;
}
const until = (far, place, wanted, bot) => waitFor(async () => (await probe(far, place, bot)) === wanted, 30_000);

for (const format of [2, 3]) {
  test(`a stop that arrives as the turn starts ends the work stopped and starts no engine, on format ${format}`, { skip: SKIP, timeout: 600_000 }, async (t) => {
    const places = await Promise.all([startPlace("node", format, { startHold: true }), startPlace("rust", format, { startHold: true })]);
    t.after(() => Promise.all(places.map((place) => place.close())));
    const seen = [];
    for (const place of places) {
      const far = await dialer(place);
      await far.sync([HANDOFF("run", place.bot("walk"))]);
      await waitFor(async () => (await readFile(place.started, "utf8").then(() => true, () => false)), 20_000);
      await far.sync([{ t: "cancel", id: "run" }]);
      const told = await far.until(result("run"));
      await waitFor(async () => !(await busy(place)), 20_000);
      seen.push({ told: shape(told), rows: rows(place), live: live(place), turns: await turns(place) });
    }
    assert.deepEqual(seen[1], seen[0]);
    assert.deepEqual(seen[1].told, { ok: false, outcome: "stopped" });
    assert.equal(seen[1].turns, 0);
    assert.deepEqual(seen[1].live, []);
  });

  test(`a bot held by a move takes no work, and the place is told as Node tells it, on format ${format}`, { skip: SKIP, timeout: 600_000 }, async (t) => {
    const places = await Promise.all([startPlace("node", format), startPlace("rust", format)]);
    t.after(() => Promise.all(places.map((place) => place.close())));
    const seen = [];
    for (const place of places) {
      const far = await dialer(place);
      const to = place.bot("walk");
      const held = await request(place.url, `/api/bot-moves/${to}`, { method: "POST", headers: jsonHeaders(place.desk), body: JSON.stringify({ v: 1, state: "moving", team: ACME }) });
      assert.equal(held.status, 200, JSON.stringify(held.body));
      await far.sync([HANDOFF("held", to)]);
      const told = await far.until(result("held"));
      seen.push({ told: shape(told), words: told.text, rows: rows(place), live: live(place), turns: await turns(place) });
    }
    assert.match(seen[1].words, /moving to Acme/);
    assert.equal(seen[1].turns, 0);
    assert.deepEqual(seen[1].live, []);
    assert.deepEqual(seen[1], seen[0]);
  });
}

async function dialer(place) {
  const far = await dialerOf(place);
  if (place.kind === "rust") await grant(place, [LAPTOP.id]);
  return far;
}

for (const format of [2, 3]) {
  test(`a grant taken back while work waits keeps that work from starting, on format ${format}`, { skip: SKIP, timeout: 600_000 }, async (t) => {
    const rust = await startPlace("rust", format, { hold: true });
    t.after(() => rust.close());
    const far = await dialer(rust);
    const to = rust.bot("walk");
    await far.sync([HANDOFF("run", to), HANDOFF("wait", to)]);
    await waitFor(async () => (await turns(rust)) === 1, 20_000);
    await grant(rust, [], false);
    await until(far, rust, "refused");
    const before = await turns(rust);
    await rust.release();
    assert.deepEqual(shape(await far.until(result("run"))), { ok: true, outcome: "done" });
    const waited = await far.until(result("wait"));
    assert.deepEqual(shape(waited), { ok: false, outcome: "provider_error" });
    assert.match(waited.text, REFUSED);
    assert.equal(await turns(rust), before, "the work that waited never started");
    await waitFor(() => live(rust).length === 0, 20_000);
  });

  test(`a line on the parent port that is over-long takes every grant back, one that is not JSON changes nothing, on format ${format}`, { skip: SKIP, timeout: 600_000 }, async (t) => {
    const rust = await startPlace("rust", format);
    t.after(() => rust.close());
    const other = { id: "computer-other", name: "Other" };
    const first = await dialer(rust);
    const second = await dialerOf(rust, other);
    assert.equal(await probe(first, rust), "taken");
    assert.equal(await probe(second, rust), "refused");

    await new Promise((resolve, reject) => rust.rust.child.stdin.write("this is not JSON\n", (error) => (error ? reject(error) : resolve())));
    await grant(rust, [LAPTOP.id, other.id]);
    await until(second, rust, "taken");
    assert.equal(await probe(first, rust), "taken", "a line that is not JSON took nothing back");

    await new Promise((resolve, reject) => rust.rust.child.stdin.write(`${"x".repeat(9_000)}\n`, (error) => (error ? reject(error) : resolve())));
    await until(first, rust, "refused");
    assert.equal(await probe(second, rust), "refused");
    await grant(rust, [LAPTOP.id, other.id]);
    assert.equal(await probe(first, rust), "refused", "the port is not read again once a line was too long");
    assert.equal(rust.rust.child.exitCode, null);
  });
}

/** What the desktop's own code says for each summary of the person's sharing, read as pinned Node reads it and as Rust does. */
test("what the pinned desktop sends over the parent port is read by Rust as the pinned server reads it", { skip: SKIP, timeout: 900_000 }, async (t) => {
  const { createLinkLimits } = await importUpstream("server/bot-link/far-side.ts");
  const rust = await startPlace("rust", 3);
  t.after(() => rust.close());
  const cloud = { id: "cloud-home", name: "My Cloud" };
  const other = { id: "computer-other", name: "Other" };
  const listed = { id: "computer-listed", name: "Listed" };
  const peers = [[LAPTOP, "computer"], [other, "computer"], [listed, "server"]];
  const fars = [];
  for (const [peer, kind] of peers) fars.push({ peer, far: await dialerOf(rust, peer, kind) });
  const kinds = { ...Object.fromEntries(peers.map(([peer, kind]) => [peerKey(peer.id), kind])), [peerKey(cloud.id)]: "cloud" };
  const summaries = [
    undefined, null, {}, { terminal: true }, { terminal: false },
    { terminal: true, serverCommands: [LAPTOP.id] }, { terminal: false, serverCommands: [LAPTOP.id] },
    { terminal: true, paused: true, serverCommands: [LAPTOP.id] }, { terminal: "yes", serverCommands: [LAPTOP.id, listed.id] },
    { terminal: true, serverCommands: [42, "", null, listed.id, listed.id] }, { terminal: true, serverCommands: "computer-laptop" },
    { serverCommands: [other.id] }, { terminal: true, serverCommands: [] }, { terminal: true, paused: false, serverCommands: [LAPTOP.id, other.id, listed.id] },
  ];
  let step = 0;
  for (const summary of summaries) {
    const said = [];
    const fact = createLinkCommandsFact({ server: () => ({ postMessage: (message) => said.push(message) }), log: (line) => assert.fail(line) });
    fact.observe(summary);
    fact.serverStarted();
    const message = said.at(-1);
    const limits = createLinkLimits({ selfKind: "computer", sourceKind: (peer) => kinds[peer], node: () => undefined, confinable: () => false });
    if (message) limits.receive(message);
    await new Promise((resolve, reject) => rust.rust.child.stdin.write(`${JSON.stringify(message ?? { type: "openmausbot:link-commands" })}\n`, (error) => (error ? reject(error) : resolve())));
    assert.equal(limits.commandsOff(peerKey(cloud.id)), !(message.on === true && message.places?.cloud !== false), "the Cloud's reading, which Rust has no place to be linked as");
    const wanted = fars.map(({ peer }) => (limits.commandsOff(peerKey(peer.id)) ? "refused" : "taken"));
    await waitFor(async () => {
      const now = [];
      for (const { far } of fars) now.push(await probe(far, rust, "cloud"));
      return JSON.stringify(now) === JSON.stringify(wanted);
    }, 30_000);
    step += 1;
    const now = [];
    for (const { far } of fars) now.push(await probe(far, rust, "cloud"));
    assert.deepEqual(now, wanted, `summary ${step}: ${JSON.stringify(summary)} sent ${JSON.stringify(message)}`);
  }
});
