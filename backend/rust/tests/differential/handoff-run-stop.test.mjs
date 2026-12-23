// Every way work another place handed over ends without an answer: the place stops it, the link ends, the person signs
// another admin in, the bot is paused, held by a move or deleted, or the server restarts. Rust against pinned Node where
// Node does the same, and against what the far place must be told where it does not.
import assert from "node:assert/strict";
import { readFile, writeFile } from "node:fs/promises";
import { DatabaseSync } from "node:sqlite";
import { join } from "node:path";
import { once } from "node:events";
import test from "node:test";
import { HANDOFF, HELLO, LAPTOP, grant, jsonHeaders, pairAs, phoneHeaders, recordOf, request, startPlace, syncOf, waitFor } from "./handoff-run-rig.mjs";

const SKIP = process.platform === "win32";

async function dialer(place) {
  const paired = await pairAs(place, LAPTOP);
  if (place.kind === "rust") await grant(place, [LAPTOP.id]);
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
  await sync([HELLO(LAPTOP)], { fresh: true });
  return { paired, got, sync, until };
}

const turns = async (place) => (await readFile(join(place.root, "prompts.jsonl"), "utf8").catch(() => "")).split("\n").filter(Boolean).length;
const runtime = (place, sql) => {
  const db = new DatabaseSync(join(place.dir, "runtime.db"), { readOnly: true });
  try { return db.prepare(sql).all().map((row) => ({ ...row })); } finally { db.close(); }
};
const result = (id) => (frame) => frame.t === "result" && frame.id === id;
const shape = ({ ok, outcome }) => ({ ok, outcome });
const busy = async (place, bot = "walk") => (await request(place.url, "/api/bots?messages=0", { headers: place.desk })).body.bots.find((one) => one.id === place.bot(bot)).tasks.some((task) => task.busy === true);

for (const format of [2, 3]) {
  test(`a place that cancels work while it runs, or while it waits, is answered stopped by Rust as by Node, on format ${format}`, { skip: SKIP, timeout: 600_000 }, async (t) => {
    const places = await Promise.all([startPlace("node", format, { hold: true }), startPlace("rust", format, { hold: true })]);
    t.after(() => Promise.all(places.map((place) => place.close())));
    const seen = [];
    for (const place of places) {
      const far = await dialer(place);
      const to = place.bot("walk");
      await far.sync([HANDOFF("run", to), HANDOFF("wait", to)]);
      await waitFor(async () => (await turns(place)) === 1, 20_000);
      await far.sync([{ t: "cancel", id: "wait" }]);
      const waiting = await far.until(result("wait"));
      await far.sync([{ t: "cancel", id: "run" }]);
      const running = await far.until(result("run"));
      await waitFor(async () => !(await busy(place)), 20_000);
      await far.sync([{ t: "cancel", id: "never-seen" }]);
      const unknown = await far.until(result("never-seen"));
      const rows = runtime(place, "SELECT status, json_extract(json, '$.outcome') AS outcome FROM assignments ORDER BY (parent_id IS NOT NULL), created_at");
      seen.push({ waiting: shape(waiting), running: shape(running), unknown: shape(unknown), rows, turns: await turns(place) });
    }
    assert.deepEqual(seen[1], seen[0]);
    assert.deepEqual(seen[1].running, { ok: false, outcome: "stopped" });
    assert.deepEqual(seen[1].turns, 1, "the work that waited never started");
  });

  test(`bye while work runs stops the turn and leaves no row running, on format ${format}`, { skip: SKIP, timeout: 600_000 }, async (t) => {
    const rust = await startPlace("rust", format, { hold: true });
    t.after(() => rust.close());
    const far = await dialer(rust);
    await far.sync([HANDOFF("run", rust.bot("walk"))]);
    await waitFor(async () => (await turns(rust)) === 1, 20_000);
    await far.sync([{ t: "bye" }]);
    await waitFor(async () => !(await busy(rust)), 20_000);
    const rows = runtime(rust, "SELECT status FROM assignments WHERE status NOT IN ('completed','failed','cancelled')");
    assert.deepEqual(rows, []);
    assert.equal((await syncOf(rust.url, far.paired.token, { ack: 0, frames: [], wait: 0 })).status, 401);
  });

  test(`unlinking the place while its work runs stops the turn, on format ${format}`, { skip: SKIP, timeout: 600_000 }, async (t) => {
    const rust = await startPlace("rust", format, { hold: true });
    t.after(() => rust.close());
    const far = await dialer(rust);
    await far.sync([HANDOFF("run", rust.bot("walk"))]);
    await waitFor(async () => (await turns(rust)) === 1, 20_000);
    const gone = await request(rust.url, `/api/bot-link/pair?computer=${LAPTOP.id}`, { method: "DELETE", headers: phoneHeaders(rust.phone.token) });
    assert.equal(gone.status, 200, JSON.stringify(gone.body));
    await waitFor(async () => !(await busy(rust)), 20_000);
    assert.deepEqual(runtime(rust, "SELECT status FROM assignments WHERE status NOT IN ('completed','failed','cancelled')"), []);
    assert.deepEqual(runtime(rust, "SELECT json_extract(json, '$.outcome') AS outcome FROM assignments ORDER BY (parent_id IS NOT NULL)"), [{ outcome: "stopped" }, { outcome: "stopped" }]);
  });

  test(`a second admin signing in ends the link and stops its work, on format ${format}`, { skip: SKIP, timeout: 600_000 }, async (t) => {
    const rust = await startPlace("rust", format, { hold: true });
    t.after(() => rust.close());
    const far = await dialer(rust);
    await far.sync([HANDOFF("run", rust.bot("walk"))]);
    await waitFor(async () => (await turns(rust)) === 1, 20_000);
    const config = JSON.parse(await readFile(join(rust.root, "config.json"), "utf8"));
    await writeFile(join(rust.root, "config.json"), JSON.stringify({ ...config, signIn: { admins: ["one@example.test", "two@example.test"] } }));
    assert.equal((await far.sync([])).status, 403);
    await waitFor(async () => !(await busy(rust)), 20_000);
    assert.deepEqual(runtime(rust, "SELECT status FROM assignments WHERE status NOT IN ('completed','failed','cancelled')"), []);
  });

  test(`a bot paused or held by a move takes no work that waited for it, and the place is told, on format ${format}`, { skip: SKIP, timeout: 600_000 }, async (t) => {
    const rust = await startPlace("rust", format, { hold: true });
    t.after(() => rust.close());
    const far = await dialer(rust);
    const to = rust.bot("walk");
    await far.sync([HANDOFF("run", to), HANDOFF("wait", to)]);
    await waitFor(async () => (await turns(rust)) === 1, 20_000);
    await writeFile(join(rust.root, "paused-bots.json"), JSON.stringify({ bots: [to] }));
    await rust.release();
    assert.deepEqual(shape(await far.until(result("run"))), { ok: true, outcome: "done" });
    const waited = await far.until(result("wait"));
    assert.deepEqual(shape(waited), { ok: false, outcome: "provider_error" });
    assert.equal(await turns(rust), 1);
    assert.match(waited.text, /paused|pause/i);
    await waitFor(() => runtime(rust, "SELECT status FROM assignments WHERE status NOT IN ('completed','failed','cancelled')").length === 0, 20_000);
  });

  test(`deleting the bot while its work runs stops the turn and tells the place, on format ${format}`, { skip: SKIP, timeout: 600_000 }, async (t) => {
    const rust = await startPlace("rust", format, { hold: true });
    t.after(() => rust.close());
    const far = await dialer(rust);
    await far.sync([HANDOFF("run", rust.bot("walk"))]);
    await waitFor(async () => (await turns(rust)) === 1, 20_000);
    const deleted = await request(rust.url, `/api/bots/${rust.bot("walk")}`, { method: "DELETE", headers: { ...jsonHeaders(), ...rust.desk } });
    assert.equal(deleted.status, 200, JSON.stringify(deleted.body));
    const told = await far.until(result("run"));
    assert.equal(told.ok, false);
    assert.deepEqual(runtime(rust, "SELECT status FROM assignments WHERE status NOT IN ('completed','failed','cancelled')"), []);
  });

  test(`a restart while work runs ends it as Rust's other cut turns end and tells the place, on format ${format}`, { skip: SKIP, timeout: 600_000 }, async (t) => {
    const rust = await startPlace("rust", format, { hold: true });
    t.after(() => rust.close());
    const far = await dialer(rust);
    await far.sync([HANDOFF("run", rust.bot("walk"))]);
    await waitFor(async () => (await turns(rust)) === 1, 20_000);
    await rust.stopRust();
    await rust.startRust();
    await grant(rust, [LAPTOP.id]);
    const again = await syncOf(rust.url, far.paired.token, { fresh: true, ack: 0, frames: [HELLO(LAPTOP)], wait: 0 });
    const told = again.body.frames.map((one) => one.frame).find(result("run"));
    const [child] = runtime(rust, "SELECT status, json_extract(json, '$.outcome') AS outcome, json_extract(json, '$.result') AS result FROM assignments WHERE parent_id IS NOT NULL");
    assert.equal(child.status, "failed");
    assert.deepEqual(shape(told), { ok: false, outcome: child.outcome });
    assert.equal(told.text, child.result);
    await waitFor(() => runtime(rust, "SELECT status FROM assignments WHERE status NOT IN ('completed','failed','cancelled')").length === 0, 20_000);
    assert.equal(await turns(rust), 1, "it was not started again");
    assert.equal((await recordOf(rust)).work.run.done.outcome, child.outcome);
  });

  test(`a restart that kills Rust while work runs ends the work interrupted and tells the place, on format ${format}`, { skip: SKIP, timeout: 600_000 }, async (t) => {
    const rust = await startPlace("rust", format, { hold: true });
    t.after(() => rust.close());
    const far = await dialer(rust);
    await far.sync([HANDOFF("run", rust.bot("walk"))]);
    await waitFor(async () => (await turns(rust)) === 1, 20_000);
    const exited = once(rust.rust.child, "exit");
    rust.rust.child.kill("SIGKILL");
    await exited;
    rust.rust.lines.close();
    await rust.startRust();
    await grant(rust, [LAPTOP.id]);
    const again = await syncOf(rust.url, far.paired.token, { fresh: true, ack: 0, frames: [HELLO(LAPTOP)], wait: 0 });
    const told = again.body.frames.map((one) => one.frame).find(result("run"));
    assert.equal(told.ok, false);
    const [child] = runtime(rust, "SELECT status, json_extract(json, '$.outcome') AS outcome, json_extract(json, '$.result') AS result FROM assignments WHERE parent_id IS NOT NULL");
    assert.equal(child.status, "failed");
    assert.deepEqual(shape(told), { ok: false, outcome: child.outcome });
    assert.equal(told.text, child.result);
    await waitFor(() => runtime(rust, "SELECT status FROM assignments WHERE status NOT IN ('completed','failed','cancelled')").length === 0, 20_000);
    assert.equal(await turns(rust), 1, "it was not started again");
  });
}
