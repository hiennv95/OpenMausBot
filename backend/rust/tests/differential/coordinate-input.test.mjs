// What `coordinate_bots` checks before anything is sent, what the route reads from its body, and the words of its
// answers, against pinned Node: the tool process's own code run with a stub harness, the route's zod schema as the
// route declares it, and `coordinateTooLong` and `coordinateResultMessage` as the server imports them.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { importUpstream } from "../../../../verification/upstream-source.mjs";
import { writer } from "./runtime-record-rig.mjs";

const { callTool } = await importUpstream("server/drivers/agents-call.ts");
const { coordinateTooLong, coordinateMessageMax } = await importUpstream("server/too-long.ts");
const { coordinateResultMessage } = await importUpstream("server/host/teammate-prompts.ts");
const { fitsOnOneLine } = await importUpstream("server/bot-profile.ts");
const { handoffFilesSchema } = await importUpstream("server/host/handoff-files.ts");
const { z } = await importUpstream("node_modules/zod/index.js");
const rust = join(dirname(writer), "coordinate_input");

const ROUTE = z.object({
  groupId: z.string().min(1).max(128).optional(),
  botIds: z.array(z.string().min(1).max(128)).min(1).max(4).refine((ids) => new Set(ids).size === ids.length),
  message: z.string().trim().min(1).max(coordinateMessageMax),
  reason: z.string().trim().max(200).optional(),
  rework: z.boolean().default(false),
  thread: z.string().trim().min(1).max(128).default("standing"), title: z.string().trim().max(80).refine(fitsOnOneLine).optional(),
  reply: z.enum(["resume", "none"]).default("resume"),
  consult: z.boolean().default(false),
  inMyFolder: z.boolean().optional(),
  done_when: z.string().trim().max(1000).optional(), answers: z.string().trim().min(1).max(128).optional(), files: handoffFilesSchema,
});
const GENERAL = `Provide 1-4 distinct botIds and a message of 1-${coordinateMessageMax} characters; thread is standing, new or the id of a thread you opened on that teammate, title one line of at most 80 characters, reply is resume or none, consult is a boolean, done_when at most 1000 characters, files at most 5 paths.`;

async function bridge(args) {
  const sent = [];
  const client = { api: async () => ({}), apiResponse: async (path, init) => { sent.push({ path, body: JSON.parse(init.body) }); return { ok: true, status: 200, body: {} }; } };
  const result = await callTool("coordinate_bots", args, { botId: "b", threadId: "t", externalRuntime: false, sharedComputers: false, client });
  return sent.length ? { body: sent[0].body } : { text: result.text };
}

function route(body) {
  const parsed = ROUTE.safeParse(body);
  if (!parsed.success) return { error: coordinateTooLong(parsed.error.issues) ?? GENERAL };
  const { groupId, botIds, message, reason, rework, thread, title, reply, consult, inMyFolder, done_when: doneWhen, answers, files } = parsed.data;
  return { call: { groupId: groupId ?? null, botIds, message, reason: reason ?? null, rework, thread, title: title ?? null, reply, consult, inMyFolder: inMyFolder ?? null, doneWhen: doneWhen ?? null, answers: answers ?? null, files: files ?? [] } };
}

function random(seed) {
  let state = seed >>> 0;
  return () => { state = (Math.imul(state, 1664525) + 1013904223) >>> 0; return state / 2 ** 32; };
}

const WORDS = ["", " ", "x", "a b", "standing", "new", "t-1_x", "bad thread!", "résumé", "😀", "line\nbreak", "\u2028", "\u00a0 pad \u00a0", "resume", "none", "maybe"];
const long = (n, ch = "a") => ch.repeat(n);
const VALID = { bot_ids: [["a"], ["a", "b"], ["x", "y", "z"]], botIds: [["a"]], message: ["Count the orders.", "  padded  ", "😀 ok"], reason: ["because"], rework: [true, false], thread: ["standing", "new", "t-1"], title: ["One line"], reply: ["resume", "none"], consult: [true, false], in_my_folder: [true, false], inMyFolder: [true], done_when: ["when done"], doneWhen: ["when done"], answers: ["r-1"], files: [["a.txt"], ["a", "b"]], group_id: ["g1"], groupId: ["g1"], extra: ["z"] };
function arg(next, key) {
  const pick = (list) => list[Math.floor(next() * list.length)];
  if (next() < 0.75) return pick(VALID[key]);
  const text = () => pick([...WORDS, long(79), long(80), long(81), long(129), long(200), long(201), long(1000), long(1001), long(12_000), long(12_001), "😀".repeat(40), "😀".repeat(41), " " + long(80) + " "]);
  switch (key) {
    case "bot_ids": case "botIds": return pick([["a"], ["a", "b"], ["a", "a"], [], ["a", "b", "c", "d"], ["a", "b", "c", "d", "e"], [""], ["x".repeat(128)], ["x".repeat(129)], [1], "a", null, [" a "]]);
    case "files": return pick([[], ["a.txt"], ["a", "b", "c", "d", "e"], ["a", "b", "c", "d", "e", "f"], ["a", "", " "], [1], "a", null, [long(2000)], [long(2001)], [" a "], ["a", " ", " ", " ", " ", " ", " "]]);
    case "consult": case "rework": case "in_my_folder": case "inMyFolder": return pick([true, false, null, "true", 1, 0]);
    case "reply": return pick(["resume", "none", "", "maybe", null, 1, " none "]);
    case "thread": return pick(["standing", "new", "t-1", "", " ", "bad id", long(128), long(129), null, 3]);
    case "group_id": case "groupId": return pick(["g1", "", "  ", null, 5, long(128), long(129)]);
    default: return pick([text(), text(), null, 3, true]);
  }
}
const KEYS = ["bot_ids", "botIds", "message", "reason", "rework", "thread", "title", "reply", "consult", "in_my_folder", "inMyFolder", "done_when", "doneWhen", "answers", "files", "group_id", "groupId", "extra"];

function cases(count, seed) {
  const next = random(seed);
  const list = [
    { bot_ids: ["a"], message: "Count the orders." },
    { botIds: ["a"], message: "Count the orders.", doneWhen: "when counted" },
    { bot_ids: ["a"], message: "m", thread: "new", title: "One line", reason: "because", reply: "none", consult: true, done_when: "x", answers: "r", files: ["f"], group_id: "g", in_my_folder: true, rework: true },
    {}, { message: "m" }, { bot_ids: ["a"] }, { bot_ids: ["a"], message: " " },
  ];
  for (let n = 0; n < count; n += 1) {
    const args = {};
    if (next() < 0.9) args[next() < 0.85 ? "bot_ids" : "botIds"] = arg(next, "bot_ids");
    if (next() < 0.9) args.message = arg(next, "message");
    for (const key of KEYS.slice(3)) if (next() < 0.25) args[key] = arg(next, key);
    list.push(args);
  }
  return list;
}

const toRoute = (body) => body;

test("what the tool checks before it sends matches pinned Node", async () => {
  const all = cases(1500, 20261224);
  const expected = [];
  for (const args of all) expected.push(await bridge(args));
  const actual = JSON.parse(execFileSync(rust, [], { input: JSON.stringify(all.map((args) => ({ kind: "bridge", args }))), encoding: "utf8", maxBuffer: 1 << 28 }));
  assert.equal(actual.length, expected.length);
  let sent = 0;
  for (const [index, one] of expected.entries()) {
    assert.deepEqual(actual[index], one, `case ${index}: ${JSON.stringify(all[index]).slice(0, 300)}`);
    if (one.body) sent += 1;
  }
  assert.ok(sent > 100 && sent < all.length - 100, `${sent} of ${all.length} were sent`);
});

test("what the route reads from the body matches pinned Node", () => {
  const bodies = [];
  const next = random(20261225);
  for (const args of cases(2500, 20261226)) {
    const body = {};
    for (const [key, value] of Object.entries(args)) body[{ bot_ids: "botIds", in_my_folder: "inMyFolder", group_id: "groupId", doneWhen: "done_when" }[key] ?? key] = value;
    if (next() < 0.2) delete body.botIds;
    bodies.push(body);
  }
  bodies.push(null, [], "x", 3);
  const base = { botIds: ["a"], message: "m" };
  for (const [field, max] of [["message", 12_000], ["reason", 200], ["title", 80], ["done_when", 1000]])
    for (const extra of [{}, { botIds: [] }, { rework: "no" }, { title: "a\nb" }, { reason: long(201), done_when: long(1001) }, { title: long(81) + "\n" }])
      bodies.push({ ...base, ...extra, [field]: long(max + 1) }, { ...base, ...extra, [field]: long(max) });
  const expected = bodies.map(route);
  const actual = JSON.parse(execFileSync(rust, [], { input: JSON.stringify(bodies.map((body) => ({ kind: "route", body: toRoute(body) }))), encoding: "utf8", maxBuffer: 1 << 28 }));
  let accepted = 0;
  let specific = 0;
  for (const [index, one] of expected.entries()) {
    assert.deepEqual(actual[index], one, `case ${index}: ${JSON.stringify(bodies[index]).slice(0, 300)}`);
    if (one.call) accepted += 1;
    if (one.error && one.error !== GENERAL) specific += 1;
  }
  assert.ok(accepted > 50 && specific > 15, `accepted ${accepted}, specific ${specific}`);
});

test("the answers read as pinned Node words them", async () => {
  const receipts = [{ botId: "a", botName: "A", outcome: "queued", detail: "d", requestId: "r", threadId: "t" }];
  const answers = [
    [true, 200, { receipts, message: "m" }], [true, 200, { receipts, error: "boom" }], [true, 200, { error: "" }], [true, 200, { error: 0 }], [true, 200, {}],
    [false, 409, { error: "nobody", instructionOnly: true }], [false, 409, { error: "nobody" }], [false, 403, {}], [false, 400, { error: 3 }], [false, 404, { error: null }],
  ];
  const { apiAnswer } = await importUpstream("server/drivers/agents-result.ts");
  const expected = answers.map(([ok, status, body]) => { const answer = apiAnswer(ok, status, body); return { text: answer.text, isError: answer.isError === true }; });
  const actual = JSON.parse(execFileSync(rust, [], { input: JSON.stringify(answers.map(([ok, status, body]) => ({ kind: "answer", ok, status, body }))), encoding: "utf8" }));
  assert.deepEqual(actual, expected);
  const outcomesSets = [[], ["queued"], ["injected"], ["queued", "injected"], ["indeterminate"], ["indeterminate", "queued"], ["failed"]];
  const messages = [];
  for (const reply of ["none", "resume", "poll"]) for (const answeredOnly of [false, true]) for (const outcomes of outcomesSets) messages.push({ kind: "message", reply, answeredOnly, outcomes });
  assert.deepEqual(JSON.parse(execFileSync(rust, [], { input: JSON.stringify(messages), encoding: "utf8" })),
    messages.map((one) => coordinateResultMessage(one.reply, one.answeredOnly, one.outcomes)));
});
