// A webhook delivery that clears every check, and the test button, start a bot's turn on pinned Node and on the Rust server
// (OMB_CLAUDE_DISPATCH=1, the fake engine). Compared: the answers, the run and receipts in routines.json, webhooks.json,
// the conversation of the run, the results conversation, and the tasks. Ids and times are replaced by their order.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { jsonHeaders, request, startPlace, waitFor } from "./handoff-run-rig.mjs";

const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g;
const HOOK = /wh_[0-9a-zA-Z_-]+/g;
const ISO = /\d{4}-\d\d-\d\dT[\d:.]+Z/g;
const TITLE_TIME = /[A-Z][a-z]{2} \d{1,2}, \d{1,2}:\d{2}\s[AP]M/g;

function normaliser() {
  const seen = new Map();
  const name = (kind, value) => {
    const key = `${kind}:${value}`;
    if (!seen.has(key)) seen.set(key, `<${kind}${seen.size}>`);
    return seen.get(key);
  };
  const walk = (value, key = "") => {
    if (Array.isArray(value)) return value.map((item) => walk(item, key));
    if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, walk(v, k)]));
    if (typeof value === "number" && /(At|Ms|cost|^at|scheduledFor)$/.test(key)) return "<number>";
    if (typeof value === "string") return value.replace(UUID, (id) => name("id", id)).replace(HOOK, (id) => name("hook", id)).replace(TITLE_TIME, "<time>").replace(ISO, "<iso>");
    return value;
  };
  return walk;
}

const read = (place, file) => JSON.parse(readFileSync(join(place.dir, file), "utf8"));
const final = (place) => { try { const run = read(place, "routines.json").runs[0]; return run && ["completed", "failed"].includes(run.status) && run.report; } catch (error) { console.error(String(error)); return false; } };

async function observe(kind, steps, options = {}, hook = {}) {
  const place = await startPlace(kind, 3, { reply: "Counted 42 orders.", env: { OMB_WEBHOOK_PORT: "0" }, ...options });
  try {
    const bot = place.bot("walk");
    const post = (path, body) => request(place.url, path, { method: "POST", headers: jsonHeaders(place.desk), body: JSON.stringify(body ?? {}) });
    const made = await post("/api/webhooks", { name: "Deploys", prompt: "Summarize", botId: bot, ...hook });
    const id = made.body.webhook.id;
    const answers = await steps({ place, post, id, made: made.body });
    await waitFor(() => final(place), 30_000);
    const run = read(place, "routines.json").runs[0];
    const threads = {};
    for (const [label, thread] of [["run", run.threadId], ["results", run.resultsThreadId]]) {
      const messages = (await request(place.url, `/api/threads/${thread}/messages?limit=50`, { headers: place.desk })).body;
      threads[label] = (messages.messages ?? messages).map(({ role, kind: type, text, automated, requestPending, automation, turnSucceeded }) => ({ role, type, text, automated, requestPending, automation, turnSucceeded }));
    }
    const bots = (await request(place.url, "/api/bots?messages=0", { headers: place.desk })).body.bots;
    const tasks = bots.find((candidate) => candidate.id === bot).tasks.map(({ title, routineRunId, threadId }) => ({ title, routineRunId, threadId })).filter((task) => task.routineRunId || / · /.test(task.title));
    const routines = read(place, "routines.json");
    const webhooks = read(place, "webhooks.json");
    const walk = normaliser();
    return walk({ answers, runs: routines.runs.map((row) => ({ ...row, keys: Object.keys(row) })), receipts: routines.webhookRunReceipts, hooks: webhooks.webhooks?.map(({ lastRunId, lastReportedThreadId, deliveryCount, deliveries, attempts }) => ({ lastRunId, lastReportedThreadId, deliveryCount, deliveries, attempts })), threads, tasks });
  } finally { await place.close(); }
}

test("the test button starts a turn and its run is settled as Node settles it", { timeout: 180_000 }, async () => {
  const steps = async ({ post, id }) => { const answer = await post(`/api/webhooks/${id}/test`); return [{ status: answer.status, body: answer.body }]; };
  const node = await observe("node", steps);
  const rust = await observe("rust", steps);
  assert.deepEqual(rust, node);
});

/** A delivery on the receiver's own port, as an outside sender makes it. */
const deliverer = async (place, made) => {
  const base = (await request(place.url, "/api/webhooks", { headers: place.desk })).body.ingress.baseUrl;
  return async (id, body = { task: "Count this week's orders" }) => {
    const response = await fetch(`${base}/hooks/${made.webhook.endpointId}/${encodeURIComponent(made.credential.secret)}`, {
      method: "POST", headers: { "content-type": "application/json", "idempotency-key": id, "x-event-type": "orders.counted" }, body: JSON.stringify(body), signal: AbortSignal.timeout(10_000),
    });
    return { status: response.status, body: await response.json().catch(() => null) };
  };
};

test("a delivery starts a run once, a retry names it, and the unfinished limit refuses another", { timeout: 240_000 }, async () => {
  const steps = async ({ place, made }) => {
    const send = await deliverer(place, made);
    const answers = [await send("delivery-1"), await send("delivery-1"), await send("delivery-2")];
    await place.release();
    await waitFor(() => final(place), 30_000);
    answers.push(await send("delivery-1"));
    return answers;
  };
  const options = { hold: true };
  const node = await observe("node", steps, options, { maxPendingRuns: 1 });
  const rust = await observe("rust", steps, options, { maxPendingRuns: 1 });
  assert.deepEqual(rust, node);
  assert.deepEqual(node.answers.map((answer) => answer.status), [202, 202, 429, 202]);
});
