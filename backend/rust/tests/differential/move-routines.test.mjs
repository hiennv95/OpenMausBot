// The routines and webhooks of a move on pinned Node and Rust, on copies of one folder: what a summary and a manifest
// list, what a key reads and takes, and how a bot's move switches them off and on again.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { ACME, CLOUD, fixture } from "./bot-move-rest-harness.mjs";
import { SERVERS, callers, dirless, fetchBoth, view } from "./cloud-send-callers.mjs";

const ROOT = "/api/cloud-send";
const FUTURE = 4_102_444_800_000;
const NAMES = ["one", "two", "three"];
const ARRANGE = `store.createGroup("Crew", [bots.one, bots.two]);`;

const routine = (id, bot, name, enabled, schedule, extra = {}) => ({
  id, name, prompt: "Report.", target: "bot", botId: bot, runOn: "maus", enabled, schedule, durationMinutes: 30, attachments: [],
  ...(schedule.type === "once" ? {} : { sameConversation: true }), ...extra, nextRunAt: enabled ? FUTURE : null, createdAt: 1, updatedAt: 1,
});
const daily = { type: "daily", time: "09:00", weekdays: [1, 2, 3, 4, 5] };
const hook = (id, bot, name, enabled) => ({
  id, endpointId: `end-${id}`, name, prompt: "p", botId: bot, runOn: "maus", enabled, createdAt: 1, updatedAt: 1, deliveryCount: 0, secretHash: "a".repeat(64),
});
const run = (id, routineId, botId, status, at, extra = {}) => ({
  id, routineId, routineName: "Morning", botId, runOn: "maus", status, scheduledFor: at, createdAt: at, finishedAt: at, triggerSource: "schedule", output: "Done.", ...extra,
});
const files = (ids) => ({
  "routines.json": {
    version: 1, frozenResultsCleared: true, runs: [
      run("run-a", "r-on", ids.one, "completed", 20), run("run-b", "r-on", ids.one, "failed", 30), run("run-w", "r-on", ids.one, "completed", 40, { triggerSource: "webhook" }),
    ], routineRequestReceipts: [], webhookRunReceipts: [], noStartOffsChecked: true, oneConversationDefaulted: true,
    routines: [
      routine("r-on", ids.one, "Morning", true, daily), routine("r-off", ids.one, "Later", false, { type: "once", at: FUTURE }),
      routine("r-two", ids.two, "Weekly", true, daily, { pushLine: "Done" }),
    ],
  },
  "webhooks.json": { version: 1, deliveries: [], attempts: [], deleted: [], webhooks: [hook("h-on", ids.one, "Orders", true), hook("h-off", ids.one, "Quiet", false), hook("h-two", ids.two, "Mail", true)] },
});

/** Masked: what each server draws or reads from its own clock. */
const OWN = new Set(["updatedAt", "changedAt", "endpointId", "secretHash", "sealedSecret"]);
const masked = (value) => {
  if (Array.isArray(value)) return value.map(masked);
  if (value && typeof value === "object") {
    return Object.fromEntries(Object.entries(value).map(([key, inner]) => [key, OWN.has(key) ? "<own>" : masked(inner)]));
  }
  return value;
};
const rows = (side, name, list) => {
  const text = readFileSync(join(side.dir, name), "utf8");
  return masked(dirless(side, JSON.parse(text)[list]));
};
const stored = (side) => ({ runs: rows(side, "routines.json", "runs"), routines: rows(side, "routines.json", "routines"), webhooks: rows(side, "webhooks.json", "webhooks") });
const sameStored = (sides, label) => assert.deepEqual(stored(sides[1]), stored(sides[0]), `stored after ${label}`);

async function asked(found, caller, method, path, body, label = "") {
  const raw = body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body);
  const [theirs, ours] = await fetchBoth(found, caller, method, path, raw);
  const [want, got] = [theirs, ours].map((answer, i) => masked(view(found.sides[i], answer)));
  assert.deepEqual(got, want, `${caller} ${method} ${path} ${raw?.slice(0, 200) ?? ""} ${label}`);
  return want;
}

const readPaths = (ids) => [
  ROOT, `${ROOT}?move=1`, `${ROOT}?bot=${ids.one}&move=1`, `${ROOT}?bot=${ids.two}&move=1`, `${ROOT}?item=bot:${ids.one}`, `${ROOT}/manifest`, `${ROOT}/manifest?bot=${ids.one}`,
  `${ROOT}/manifest?attachments=0&files=0`, `${ROOT}/kind?key=routine:r-on`, `${ROOT}/kind?key=routine:r-two`, `${ROOT}/kind?key=routine:nothing`, `${ROOT}/kind?key=webhook:h-on`,
  `${ROOT}/kind?key=webhook:h-off`, `${ROOT}/kind?key=webhook:nothing`, `${ROOT}/kind?key=call:nothing`, `${ROOT}/changes?bots=${ids.one},${ids.two}`,
];

const put = (key, record, extra = {}) => ({ v: 1, key, dataDir: "/elsewhere/data", record, ...extra });
const arriving = (id, bot, extra = {}) => ({
  id, name: "Arrived", prompt: "Read /elsewhere/data/notes/a.txt, then /elsewhere/data.", target: "bot", botId: bot, runOn: "maus", schedule: daily, durationMinutes: 45,
  attachments: [], sameConversation: true, createdAt: 7, enabled: true, ...extra,
});
const webhookRecord = (id, bot, extra = {}) => ({ id, endpointId: "end-there", name: " Orders in ", prompt: " From /elsewhere/data/x ", botId: bot, runOn: "maus", enabled: true, createdAt: 9, updatedAt: 9, deliveryCount: 3, ...extra });

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`routines and webhooks in a move's reads, format ${format}, ${server}`, { timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange: ARRANGE, config, files });
    const ids = found.live.ids;
    for (const caller of found.who) for (const path of readPaths(ids)) await asked(found, caller, "GET", path);
    const summary = (await asked(found, "owner", "GET", `${ROOT}?move=1`)).body;
    if (summary.items) {
      assert.deepEqual(summary.items.filter((item) => item.kind === "routine").map((item) => item.id), ["r-on", "r-off", "r-two"]);
      assert.deepEqual(summary.items.filter((item) => item.kind === "webhook").map((item) => item.id), ["h-on", "h-off", "h-two"]);
      for (const name of ["one", "two"]) assert.ok(summary.items.some((item) => item.id === ids[name]), "a bot with an automation goes");
    }
  });
}

for (const format of [2, 3]) {
  test(`routines and webhooks arrive as Node keeps them, format ${format}`, { timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange: ARRANGE, config: SERVERS["one owner"], files });
    const ids = found.live.ids;
    const send = async (caller, body, label) => {
      const answer = await asked(found, caller, "PUT", `${ROOT}/kind`, body, label);
      sameStored(found.sides, `${label ?? ""} ${JSON.stringify(body).slice(0, 200)}`);
      return answer;
    };
    await t.test("refused as Node refuses", async () => {
      for (const caller of found.who) await send(caller, put("routine:r-x", {}), "every caller");
      for (const record of [null, 5, "x", [], {}]) await send("admin phone", put("routine:r-new", record), "no record");
      for (const [key, value] of [["id", "a b"], ["name", 5], ["name", "n".repeat(201)], ["target", "x"], ["botId", ""], ["runOn", "moon"], ["schedule", []], ["durationMinutes", "3"], ["createdAt", null], ["botIds", null], ["groupId", "g".repeat(129)]]) {
        assert.equal((await send("admin phone", put("routine:r-new", arriving("r-new", ids.one, { [key]: value })), key)).status, 400, key);
      }
      assert.equal((await send("admin phone", put("routine:r-new", arriving("r-new", "ghost")), "no bot")).status, 409);
      assert.equal((await send("admin phone", put("routine:r-on", arriving("r-on", ids.one), { absent: true }), "held")).status, 409);
      assert.equal((await send("admin phone", put("webhook:h-on", webhookRecord("h-on", ids.one), { absent: true }), "held")).status, 409);
      assert.equal((await send("admin phone", put("webhook:h-new", webhookRecord("h-other", ids.one)), "another id")).status, 400);
      assert.equal((await send("admin phone", put("webhook:h-new", webhookRecord("h-new", ids.one, { name: "  " })), "no name")).status, 400);
      assert.equal((await send("admin phone", put("webhook:h-new", webhookRecord("h-new", " ")), "no bot named")).status, 400);
      assert.equal((await send("admin phone", put("webhook:h-new", webhookRecord("h-new", "ghost")), "no bot")).status, 409);
      assert.equal((await send("admin phone", put("webhook:h-on", webhookRecord("h-on", ids.one, { automationId: "x" })), "another action")).status, 409);
    });
    await t.test("a new one is off, one already here keeps its switch", async () => {
      await send("admin phone", put("routine:r-new", arriving("r-new", ids.one, { pushLine: "  Done\u0007 now ", other: 1 }), { absent: true, runs: [run("run-n", "r-new", ids.one, "completed", 5), run("run-x", "r-other", ids.one, "completed", 6), run("run-q", "r-new", ids.one, "queued", 7), { id: "bad" }] }), "new");
      await send("owner", put("routine:r-on", arriving("r-on", ids.two, { name: "Moved over" })), "held and on");
      await send("admin phone", put("routine:r-off", arriving("r-off", ids.one, { schedule: { type: "once", at: FUTURE } , sameConversation: false }) ), "held and off");
      await send("admin phone", put("webhook:h-new", webhookRecord("h-new", ids.two, { eventTypes: ["push", " push ", ""], payloadFilter: { "a.b": " c " }, sameConversation: true })), "new webhook");
      await send("admin phone", put("webhook:h-on", webhookRecord("h-on", ids.two, { maxPendingRuns: 3, delivery: "post" })), "held webhook");
      await send("admin phone", put("webhook:h-off", webhookRecord("h-off", ids.one)), "held and off");
      assert.deepEqual(stored(found.sides[1]).routines.map((row) => [row.id, row.enabled]), [["r-new", false], ["r-on", true], ["r-off", false], ["r-two", true]]);
    });
    await t.test("the routes and reads that keep them in memory see what arrived", async () => {
      for (const path of ["/api/routines", "/api/webhooks"]) {
        const answers = await found.both("owner", "GET", path);
        const [want, got] = answers.map((answer, i) => masked(dirless(found.sides[i], answer.body.routines ?? answer.body.webhooks)));
        assert.deepEqual(got, want, path);
      }
      for (const path of readPaths(ids)) await asked(found, "owner", "GET", path, undefined, "after");
    });
  });
}

const BOTS = ["one", "two"];
for (const format of [2, 3]) {
  test(`a bot's move switches its routines and webhooks as Node does, format ${format}`, { timeout: 900_000 }, async (t) => {
    const world = await fixture(t, format, { names: BOTS, arrange: ARRANGE, files });
    const { ids, move, both, agree, cross, reboot } = world;
    const sides = () => [world.live.node, world.live.rust];
    const check = async (label) => {
      await agree(label);
      sameStored(sides(), label);
    };
    const on = () => Object.fromEntries([...stored(world.live.rust).routines, ...stored(world.live.rust).webhooks].map((row) => [row.id, row.enabled]));
    const moving = (bot, team = CLOUD) => move(bot, { v: 1, state: "moving", team });
    const release = (bot) => both("DELETE", `/api/bot-moves/${ids[bot]}`);

    await t.test("held: off, what was on kept by key; let go: on again", async () => {
      const held = await moving("one");
      assert.deepEqual(held.rust.body.movedTo.held, ["routine:r-on", "webhook:h-on"]);
      await check("held");
      assert.deepEqual(on(), { "r-on": false, "r-off": false, "r-two": true, "h-on": false, "h-off": false, "h-two": true });
      await moving("one");
      await check("held again");
      await reboot();
      await release("one");
      await check("released");
      assert.deepEqual(on(), { "r-on": true, "r-off": false, "r-two": true, "h-on": true, "h-off": false, "h-two": true });
    });

    await t.test("gone to My Cloud and back: routines on again, webhooks named and left off", async () => {
      await moving("one");
      await move("one", { v: 1, state: "moved", team: CLOUD });
      await check("moved");
      await move("one", { v: 1, state: "returning", team: CLOUD });
      await check("returning");
      const arrived = await move("one", { v: 1, state: "arrived", team: CLOUD, on: ["routine:r-on", "webhook:h-on", "routine:r-two", "routine:ghost"] });
      assert.equal(arrived.rust.status, 200);
      await check("arrived");
      assert.deepEqual(on(), { "r-on": true, "r-off": false, "r-two": true, "h-on": false, "h-off": false, "h-two": true });
      await move("one", { v: 1, state: "arrived", team: CLOUD, on: ["routine:r-on"] });
      await check("arrived again");
    });

    await t.test("gone into a team: its routines are gone from here, its webhooks stay off", async () => {
      await moving("two", ACME);
      await check("held for a team");
      await move("two", { v: 1, state: "moved", team: ACME });
      await check("in the team");
      assert.deepEqual(on(), { "r-on": true, "r-off": false, "h-on": false, "h-off": false, "h-two": false });
    });

    await t.test("each opens the folder the other wrote", async () => {
      await cross();
      for (const bot of BOTS) await both("GET", `/api/bot-moves/${ids[bot]}`);
      await check("after the swap");
    });
  });

  test(`a kill -9 while a bot is held never leaves a routine off that no hold will switch on, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const world = await fixture(t, format, { names: BOTS, arrange: ARRANGE, files });
    const { ids, ownerHeaders, startRust, request } = world;
    const ask = (method, body) => request(world.live.rust.url, `/api/bot-moves/${ids.one}`, {
      method, headers: { "content-type": "application/json", ...ownerHeaders(world.live.rust.url) }, ...(body ? { body: JSON.stringify(body) } : {}),
    });
    const held = () => JSON.parse(readFileSync(join(world.live.rust.dir, "bots.json"), "utf8")).find((bot) => bot.id === ids.one).movedTo?.held ?? [];
    const off = () => [...stored(world.live.rust).routines, ...stored(world.live.rust).webhooks].filter((row) => ["r-on", "h-on"].includes(row.id) && !row.enabled).map((row) => row.id);
    const restart = async () => {
      await new Promise((resolve) => (world.live.rust.child.exitCode === null && world.live.rust.child.signalCode === null ? world.live.rust.child.once("exit", resolve) : resolve()));
      world.live.rust = await startRust(world.live.rust.dir);
    };
    let interrupted = 0;
    for (let delay = 0; delay < 24; delay += 2) {
      const sent = ask("POST", { v: 1, state: "moving", team: CLOUD }).catch(() => null);
      await new Promise((resolve) => setTimeout(resolve, delay));
      world.live.rust.child.kill("SIGKILL");
      await sent;
      await restart();
      for (const id of off()) assert.ok(held().some((key) => key.endsWith(`:${id}`)), `${id} off and not kept, killed after ${delay} ms`);
      if (held().length && off().length < 2) interrupted += 1;
      const again = await ask("POST", { v: 1, state: "moving", team: CLOUD });
      assert.equal(again.status, 200, JSON.stringify(again.body));
      assert.deepEqual(off(), ["r-on", "h-on"]);
      assert.equal((await ask("DELETE")).status, 200);
      assert.deepEqual(off(), [], "on again");
      assert.deepEqual(held(), []);
    }
    t.diagnostic(`holds cut half-way: ${interrupted}`);
  });
}

for (const format of [2, 3]) {
  test(`a routine whose time passed during a move is refused switching on as Node refuses it, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const world = await fixture(t, format, {
      names: ["gone"],
      arrange: `store.patchBot(bots.gone, { movedTo: { team: ${JSON.stringify(ACME)}, state: "moving", at: 1, held: ["routine:r-past"] } });`,
      files: (ids) => ({ "routines.json": { version: 1, frozenResultsCleared: true, runs: [], routineRequestReceipts: [], webhookRunReceipts: [], noStartOffsChecked: true, oneConversationDefaulted: true,
        routines: [routine("r-past", ids.gone, "Once", false, { type: "once", at: 1_000 })] } }),
    });
    const [theirs, ours] = await Promise.all([world.live.node, world.live.rust].map((side) => world.request(side.url, `/api/bot-moves/${world.ids.gone}`, { method: "DELETE", headers: world.ownerHeaders(side.url) })));
    assert.equal(theirs.status, 400, JSON.stringify(theirs.body));
    assert.deepEqual(ours, theirs);
  });
}
