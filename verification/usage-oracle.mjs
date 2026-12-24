import assert from "node:assert/strict";
import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { importUpstream } from "./upstream-source.mjs";

const { json, readBody } = await importUpstream("server/harness/http.ts");
const { dispatchRoutes } = await importUpstream("server/routes/table.ts");
const { createUsageRoutes } = await importUpstream("server/routes/usage.ts");
const { createUsageCapRoutes } = await importUpstream("server/routes/usage-caps.ts");
const { createUsageCapGate } = await importUpstream("server/host/usage-cap-gate.ts");

const NOW = "2026-12-24T12:00:00.000Z";
const BOTS = ["bot-a", "bot-b", "bot-c"];
const row = (at, extra) => ({ at, botId: "bot-a", botName: "Alpha", threadId: "t-1", instanceId: "claude-1", driverKind: "claude", model: "sonnet", input: 1000, output: 200, costUsd: 0.25, trigger: { kind: "owner" }, ...extra });
const DECEMBER = [
  row("2026-12-01T08:00:00.000Z", { cachedInput: 400, costSource: "estimated", section: "Sales" }),
  row("2026-12-24T09:00:00.000Z", { model: "opus", input: 5000, output: 900, costUsd: 1.5, turnId: "turn-1", billing: "subscription", trigger: { kind: "user", email: "Person@Example.test", label: "P" } }),
  row("2026-12-24T09:00:00.500Z", { model: "haiku", input: 300, output: 50, costUsd: 0.01, turnId: "turn-1", billing: "subscription", trigger: { kind: "user", email: "Person@Example.test", label: "P" } }),
  row("2026-12-24T10:00:00.000Z", { botId: "bot-b", botName: "", threadId: "t-2", driverKind: "codex", instanceId: "codex-1", model: "gpt-5", input: 700.9, output: -5, cachedInput: 900, costUsd: null, trigger: { kind: "routine", routineId: "r-1", label: "Morning, \"brief\"" } }),
  row("2026-12-24T11:00:00.000Z", { botId: "bot-c", botName: "=SUM(A1)", threadId: "t-3", driverKind: "ollama", instanceId: "local-1", model: "llama", input: 2000, output: 100, costUsd: 0.3, billing: "local", turnId: "turn-9", trigger: { kind: "bot", botId: "bot-a", email: "lead@example.test" }, section: "Ops" }),
  row("2026-12-23T23:59:59.999Z", { trigger: { kind: "helper", botId: "bot-a", job: "title" }, model: "haiku", costUsd: 0.02, billing: "metered" }),
  row("2026-12-24T11:30:00.000Z", { trigger: { kind: "user", label: "Guest Name" }, costUsd: 0.4 }),
  row("2026-12-20T03:10:00.000Z", { turnId: "turn-5", startedAt: "2026-12-19T23:50:00.000Z", endedAt: "2026-12-20T03:10:00.000Z", outcome: { status: "error", reason: "x" }, tools: 4, reasoning: 120, billing: "subscription", costUsd: 0.6 }),
  row("2026-12-20T03:10:00.100Z", { turnId: "turn-5", model: "haiku", tools: 2, startedAt: "2026-12-19T23:50:00.000Z", endedAt: "bad", costUsd: null }),
];
const NOVEMBER = [
  row("2026-11-30T23:00:00.000Z", { botId: "bot-b", botName: "Beta", input: 10, output: 10, costUsd: 0.05 }),
  row("2026-11-15T12:00:00.000Z", { trigger: { kind: "routine", label: "Weekly" }, costUsd: 2 }),
];
const LINES = (rows) => rows.map((value) => JSON.stringify(value)).join("\n");
const DECEMBER_FILE = `${LINES(DECEMBER)}\nnot json\n${JSON.stringify({ at: "2026-12-24T01:00:00.000Z", botId: "bot-a" })}\n${JSON.stringify(row("2026-12-24T11:45:00.000Z", { costUsd: 0.7, input: 50, output: 50 }))}`;
const NOVEMBER_FILE = `${LINES(NOVEMBER)}\n`;

const range = "from=2026-11-01&to=2026-12-31";
const CALLS = [
  ["caps: none saved", "GET", "/api/usage/caps"],
  ["insights: month in UTC", "GET", "/api/usage/insights?from=2026-12-01&to=2026-12-24"],
  ["insights: one day in Saigon", "GET", "/api/usage/insights?from=2026-12-24&to=2026-12-24&tz=Asia/Ho_Chi_Minh"],
  ["insights: a week in New York", "GET", "/api/usage/insights?from=2026-12-18&to=2026-12-24&tz=America/New_York"],
  ["insights: zone in lower case", "GET", "/api/usage/insights?from=2026-12-20&to=2026-12-24&tz=europe/london"],
  ["insights: no from", "GET", "/api/usage/insights?to=2026-12-24"],
  ["insights: bad zone", "GET", "/api/usage/insights?from=2026-12-01&to=2026-12-24&tz=Mars/Base"],
  ["insights: empty", "GET", "/api/usage/insights?from=2026-06-01&to=2026-06-30"],
  ...["bot", "model", "user", "day", "engine", "routine", "department"].map((groupBy) => [`usage by ${groupBy}`, "GET", `/api/usage?${range}&groupBy=${groupBy}`]),
  ["usage: default grouping", "GET", `/api/usage?${range}`],
  ["usage: split by model", "GET", `/api/usage?${range}&groupBy=bot&splitBy=model`],
  ["usage: split same as group", "GET", `/api/usage?${range}&groupBy=model&splitBy=model`],
  ["usage: one day", "GET", "/api/usage?from=2026-12-24&to=2026-12-24&groupBy=user"],
  ["usage: empty month", "GET", "/api/usage?from=2026-01-01&to=2026-01-31"],
  ["usage: bad grouping", "GET", `/api/usage?${range}&groupBy=colour`],
  ["usage: bad split", "GET", `/api/usage?${range}&splitBy=bot`],
  ["usage: from after to", "GET", "/api/usage?from=2026-12-02&to=2026-12-01"],
  ["usage: no such day", "GET", "/api/usage?from=2026-02-31&to=2026-03-01"],
  ["usage: over a year", "GET", "/api/usage?from=2025-01-01&to=2026-12-31"],
  ["usage: malformed", "GET", "/api/usage?from=2026-1-1&to=2026-12-31"],
  ["csv", "GET", `/api/usage.csv?${range}`],
  ["csv: bad range", "GET", "/api/usage.csv?from=x&to=2026-12-31"],
  ["caps: save", "PUT", "/api/usage/caps", { server: { dailyUsd: 1, monthlyTokens: 500, dailyTokens: 0 }, bots: { "bot-a": { dailyUsd: 0.5, monthlyUsd: 3.25 }, "bot-b": {} } }],
  ["caps: after save", "GET", "/api/usage/caps"],
  ["usage with caps", "GET", "/api/usage?from=2026-12-01&to=2026-12-31&groupBy=engine"],
  ["caps: everything", "PUT", "/api/usage/caps", { stops: "everything", server: { monthlyUsd: 100 } }],
  ["caps: unknown bot", "PUT", "/api/usage/caps", { bots: { "bot-z": { dailyUsd: 1 } } }],
  ["caps: bad stops", "PUT", "/api/usage/caps", { stops: "sometimes" }],
  ["caps: negative", "PUT", "/api/usage/caps", { server: { dailyUsd: -1 } }],
  ["caps: too big", "PUT", "/api/usage/caps", { server: { dailyUsd: 1000001 } }],
  ["caps: fractional tokens", "PUT", "/api/usage/caps", { server: { dailyTokens: 1.5 } }],
  ["caps: text amount", "PUT", "/api/usage/caps", { server: { dailyUsd: "1" } }],
  ["caps: unknown field", "PUT", "/api/usage/caps", { server: { weeklyUsd: 1 } }],
  ["caps: unknown key", "PUT", "/api/usage/caps", { limit: 1 }],
  ["caps: array", "PUT", "/api/usage/caps", []],
  ["caps: empty object", "PUT", "/api/usage/caps", {}],
  ["caps: after the last save", "GET", "/api/usage/caps"],
];
const ENV = { OMB_USAGE_CAP_DAILY_USD: "2", OMB_USAGE_CAP_STOPS: " Everything ", OMB_USAGE_CAP_MONTHLY_TOKENS: "1.5", OMB_USAGE_CAP_DAILY_TOKENS: "4000" };
const ENV_CALLS = [
  ["env: caps", "GET", "/api/usage/caps"],
  ["env: save keeps the saved stops", "PUT", "/api/usage/caps", { stops: "unattended", bots: { "bot-c": { monthlyTokens: 100 } } }],
];

const root = await realpath(await mkdtemp(join(tmpdir(), "omb-usage-oracle-")));
let server;
try {
  await mkdir(join(root, "usage"), { recursive: true });
  await writeFile(join(root, "usage", "2026-12.jsonl"), DECEMBER_FILE);
  await writeFile(join(root, "usage", "2026-11.jsonl"), NOVEMBER_FILE);
  let saved;
  const routesFor = (env) => {
    const gate = createUsageCapGate({ dataDir: root, caps: () => saved, botName: () => undefined, notice: () => {}, log: () => {}, now: () => new Date(NOW), env });
    const missing = () => { throw new Error("traces are not part of this oracle"); };
    return [
      createUsageRoutes({ dataDir: root, prices: () => null, budget: () => null, caps: (auth) => (auth.scopes.includes("admin") ? gate.view() : null), onPlan: () => false, currency: () => "USD", recorder: { live: () => [] }, messages: missing, liveBot: () => null, heldValues: () => [], canSee: () => () => true, rowFor: () => (value) => value }),
      createUsageCapRoutes({ view: () => gate.view(), botExists: (id) => BOTS.includes(id), save: (caps) => { saved = caps; } }),
    ];
  };
  const plain = routesFor({});
  const withEnv = routesFor(ENV);
  server = createServer(async (req, res) => {
    const url = new URL(req.url, "http://localhost");
    try {
      const handled = await dispatchRoutes(req.headers["x-env"] ? withEnv : plain, { req, res, url, path: url.pathname, method: req.method, auth: { kind: "loopback", scopes: ["admin"] }, json, readBody });
      if (!handled) json(res, 404, { error: "passed on" });
    } catch (error) {
      json(res, 500, { error: String(error) });
    }
  });
  await new Promise((ready) => server.listen(0, "127.0.0.1", ready));
  const send = async ([label, method, path, body], headers = {}) => {
    const sent = body === undefined ? undefined : JSON.stringify(body);
    const response = await fetch(`http://127.0.0.1:${server.address().port}${path}`, { method, headers, ...(sent === undefined ? {} : { body: sent }) });
    const type = response.headers.get("content-type") ?? "";
    const kept = Object.fromEntries(["content-type", "content-disposition", "cache-control"].map((name) => [name, response.headers.get(name)]));
    return { label, method, path, ...(sent === undefined ? {} : { sent }), status: response.status, headers: kept, ...(type.startsWith("application/json") ? { answer: await response.json() } : { text: await response.text() }) };
  };
  const outcomes = [];
  for (const call of CALLS) outcomes.push(await send(call));
  const savedPlain = saved;
  for (const call of ENV_CALLS) outcomes.push({ ...(await send(call, { "x-env": "1" })), env: true });
  assert.deepEqual(outcomes.filter(({ status }) => status >= 500), []);
  process.stdout.write(JSON.stringify({ reference: "verification/upstream.lock", now: NOW, env: ENV, files: { "2026-12.jsonl": DECEMBER_FILE, "2026-11.jsonl": NOVEMBER_FILE }, outcomes, saved: { plain: savedPlain, env: saved } }, null, 1) + "\n");
} finally {
  server?.close();
  await rm(root, { recursive: true, force: true });
}
