import assert from "node:assert/strict";
import { mkdir, mkdtemp, readFile, realpath, rm } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { importUpstream } from "./upstream-source.mjs";

const { json, readBody } = await importUpstream("server/harness/http.ts");
const { dispatchRoutes } = await importUpstream("server/routes/table.ts");
const { createDataRoutes } = await importUpstream("server/data/routes.ts");
const { createDataEngine } = await importUpstream("server/data/engine.ts");
const { DataSheetRegistry } = await importUpstream("server/data/sheet.ts");

const SEED = [
  "CREATE TABLE orders AS SELECT * FROM (VALUES (1, 'north', 9.5::DOUBLE, DATE '2026-01-02', TIMESTAMP '2026-01-02 03:04:05'), (2, 'south', 3.25, DATE '2026-02-10', TIMESTAMP '2026-02-10 00:00:00'), (3, 'north', 7, DATE '2026-03-31', NULL), (4, NULL, NULL, NULL, TIMESTAMP '2026-04-01 12:00:00')) t(id, region, total, day, seen)",
  "CREATE TABLE \"Order Items\" AS SELECT range AS \"select\", 'a%b_' || range AS \"my name\", [range] AS list, {'k': range} AS pair, range::DECIMAL(10,2) AS price, range % 2 = 0 AS even FROM range(6)",
  "CREATE TABLE odd AS SELECT * FROM (VALUES ('NaN'::DOUBLE, 5), ('Infinity', 5), (1e-7, 5), (1234567.891, 5)) t(x, same)",
  "CREATE TABLE empty_one (a INTEGER, b VARCHAR)",
  "CREATE VIEW northern AS SELECT id, region FROM orders WHERE region = 'north'",
];
const page = (extra) => ["POST", "/page", { offset: 0, limit: 10, ...extra }];
const run = (extra) => ["POST", "/run", extra];
/** [label, method, path under the bot's data, body]; a string body is sent as it is, `around` holds `repeat` times "x". */
const CALLS = [
  ["sheet", "GET", ""],
  ["page", ...page({ table: "orders" })],
  ["page: folded name, sorted down", ...page({ table: "ORDERS", sort: { column: "TOTAL", direction: "desc" } })],
  ["page: sorted up, nulls last", ...page({ table: "main.orders", sort: { column: "region", direction: "asc" } })],
  ["page: offset and limit", ...page({ table: "orders", offset: 1, limit: 2 })],
  ["page: past the end", ...page({ table: "orders", offset: 50 })],
  ["page: filter", ...page({ table: "orders", filter: " NORTH " })],
  ["page: filter with LIKE characters", ...page({ table: "Order Items", filter: "%b_3" })],
  ["page: filter by column", ...page({ table: "\"Order Items\"", filter: "1", filterColumn: "price" })],
  ["page: filter by a missing column", ...page({ table: "orders", filterColumn: "regon" })],
  ["page: sort by a missing column", ...page({ table: "orders", sort: { column: "totl", direction: "asc" } })],
  ["page: quote in the filter", ...page({ table: "orders", filter: "' OR 1=1 --" })],
  ["page: view", ...page({ table: "northern", sort: { column: "id", direction: "asc" } })],
  ["page: empty table", ...page({ table: "empty_one" })],
  ["page: missing table", ...page({ table: "ordres" })],
  ["page: SQL for a name", ...page({ table: "(SELECT 1)" })],
  ["page: neither", ...page({})],
  ["page: both", ...page({ table: "orders", cardId: "c_1" })],
  ["page: missing card", ...page({ cardId: "c_9" })],
  ["page: wrong types", "POST", "/page", { table: 5, cardId: "x", offset: -1, limit: 5000, sort: { column: 1, direction: "up", more: 1 }, filter: "x".repeat(201), filterColumn: "", a: 1, b: 2 }],
  ["page: nothing given", "POST", "/page", {}],
  ["page: fractions and nulls", "POST", "/page", { table: "", offset: 1.5, limit: 0, sort: null, filter: null }],
  ["page: long names", "POST", "/page", { table: "x".repeat(301), offset: 1e20, limit: 1, sort: [], extra: true }],
  ["page: unsafe numbers", "POST", "/page", { table: "orders", offset: -1e20, limit: 1e20 }],
  ["page: an array", "POST", "/page", []],
  ["page: a string", "POST", "/page", "\"text\""],
  ["page: null", "POST", "/page", "null"],
  ["page: broken JSON", "POST", "/page", "{"],
  ["page: no body", "POST", "/page", ""],
  ["page: too large", "POST", "/page", { around: ['{"table":"', '"}'], repeat: 256_000 }],
  ["run", ...run({ sql: "SELECT region, count(*) AS n FROM orders GROUP BY ALL ORDER BY ALL;", title: "By region" })],
  ["run: no title", ...run({ sql: "SELECT 7 AS n" })],
  ["page: card", ...page({ cardId: "c_1", sort: { column: "n", direction: "desc" } })],
  ["run: edit", ...run({ cardId: "c_1", sql: "SELECT 9 AS n" })],
  ["page: edited card", ...page({ cardId: "c_1" })],
  ["run: live edit", ...run({ cardId: "c_1", sql: "SELECT 10 AS n", live: true, title: "Ten" })],
  ["run: failed live edit", ...run({ cardId: "c_1", sql: "SELECT nope FROM orders", live: true })],
  ["page: card after a failed live edit", ...page({ cardId: "c_1" })],
  ["run: failed edit", ...run({ cardId: "c_2", sql: "SELECT nope FROM orders" })],
  ["run: failed new", ...run({ sql: "SELECT * FROM ordrs" })],
  ["page: failed card", ...page({ cardId: "c_3" })],
  ["run: write", ...run({ sql: "DELETE FROM orders" })],
  ["run: write over a card", ...run({ cardId: "c_1", sql: "DROP TABLE orders" })],
  ["run: create", ...run({ sql: "CREATE TABLE x AS SELECT 1" })],
  ["run: not a result", ...run({ sql: "SHOW TABLES" })],
  ["run: two statements", ...run({ sql: "SELECT 1; SELECT 2" })],
  ["run: empty", ...run({ sql: "" })],
  ["run: live without a card", ...run({ sql: "SELECT 1", live: true })],
  ["run: missing card", ...run({ cardId: "c_77", sql: "SELECT 1" })],
  ["run: wrong types", "POST", "/run", { sql: 1, cardId: 2, title: "t".repeat(201), chart: { type: "donut", x: 1, limit: 0, z: 1 }, vegaLite: [], live: "yes", path: "/tmp/x" }],
  ["run: long SQL", "POST", "/run", { around: ['{"sql":"', '"}'], repeat: 100_001 }],
  ["run: more rows than a card keeps", ...run({ sql: "SELECT * FROM range(1000001)", title: "Many" })],
  ["patch", "PATCH", "/cards/c_1", { title: "Renamed", pinned: true }],
  ["patch: nothing", "PATCH", "/cards/c_1", {}],
  ["patch: not allowed", "PATCH", "/cards/c_1", { sql: "SELECT 1", title: "", pinned: 1 }],
  ["patch: missing card", "PATCH", "/cards/c_77", {}],
  ["cancel: ready card", "POST", "/cancel", { cardId: "c_1" }],
  ["cancel: missing card", "POST", "/cancel", { cardId: "c_77" }],
  ["cancel: no card", "POST", "/cancel", {}],
  ["stats", "GET", "/tables/ORDERS/stats"],
  ["stats: quoted name", "GET", "/tables/Order%20Items/stats"],
  ["stats: view", "GET", "/tables/northern/stats"],
  ["stats: empty table", "GET", "/tables/empty_one/stats"],
  ["stats: missing table", "GET", "/tables/nope/stats"],
  ["stats: bad encoding", "GET", "/tables/%/stats"],
  ["stats: bad UTF-8", "GET", "/tables/%ff/stats"],
  ["histogram: number", "GET", "/tables/orders/histogram?column=total&bins=4"],
  ["histogram: default bins", "GET", "/tables/orders/histogram?column=ID"],
  ["histogram: date", "GET", "/tables/orders/histogram?column=day&bins=3"],
  ["histogram: timestamp", "GET", "/tables/orders/histogram?column=seen&bins=2"],
  ["histogram: text", "GET", "/tables/orders/histogram?column=region"],
  ["histogram: list", "GET", "/tables/Order%20Items/histogram?column=list"],
  ["histogram: column with a space", "GET", "/tables/Order%20Items/histogram?column=my+name&bins=2"],
  ["histogram: decimal", "GET", "/tables/Order%20Items/histogram?column=price&bins=500"],
  ["histogram: not finite", "GET", "/tables/odd/histogram?column=x&bins=3"],
  ["histogram: one value", "GET", "/tables/odd/histogram?column=same"],
  ["histogram: empty table", "GET", "/tables/empty_one/histogram?column=a"],
  ["histogram: missing column", "GET", "/tables/orders/histogram?column=regin"],
  ["histogram: no column", "GET", "/tables/orders/histogram"],
  ["image: table card", "GET", "/cards/c_1/image"],
  ["image: missing card", "GET", "/cards/c_77/image"],
  ["export: wrong types", "POST", "/export", { cardId: "c_1", format: "pdf", path: "/tmp/x" }],
  ["no route", "GET", "/nothing"],
  ["no route: method", "PUT", "/page", {}],
  ["no route: card id", "DELETE", "/cards/x"],
  ["no route: deeper", "GET", "/tables/orders/stats/more"],
  ["delete", "DELETE", "/cards/c_1"],
  ["delete: again", "DELETE", "/cards/c_1"],
  ["sheet: at the end", "GET", ""],
];

const root = await realpath(await mkdtemp(join(tmpdir(), "omb-data-routes-oracle-")));
const engine = createDataEngine({ dataDir: root, botFolder: (id) => join(root, "bots", id), env: {} });
let server;
try {
  await mkdir(join(root, "bots", "fixture-bot"), { recursive: true });
  const database = await engine.forBot("fixture-bot");
  for (const sql of SEED) await database.run(sql, { connection: "panel" });
  const missing = () => { throw new Error("chart fixture is not mounted"); };
  let frames = 0;
  const sheets = new DataSheetRegistry({ broadcast: () => { frames++; }, dropResult: (_bot, name) => database.dropResult(name), dir: (id) => join(root, "bots", id) });
  const routes = [createDataRoutes({ bot: (id) => (id === "fixture-bot" ? { id } : undefined), engine, sheets, compileChart: missing, validateVegaLite: missing, renderer: {}, exportRoots: () => [root] })];
  server = createServer(async (req, res) => {
    const url = new URL(req.url, "http://localhost");
    try {
      const handled = await dispatchRoutes(routes, { req, res, url, path: url.pathname, method: req.method, auth: { kind: "loopback", scopes: ["admin"] }, json, readBody });
      if (!handled) json(res, 404, { error: "passed on" });
    } catch (error) {
      json(res, 500, { error: String(error) });
    }
  });
  await new Promise((ready) => server.listen(0, "127.0.0.1", ready));
  const outcomes = [];
  for (const [label, method, path, body] of CALLS) {
    const before = frames;
    const sent = body === undefined ? undefined : typeof body === "string" ? body : body.around ? body.around.join("x".repeat(body.repeat)) : JSON.stringify(body);
    const response = await fetch(`http://127.0.0.1:${server.address().port}/api/bots/fixture-bot/data${path}`, { method, body: sent });
    const headers = Object.fromEntries(["cache-control", "content-type", "x-content-type-options"].map((name) => [name, response.headers.get(name)]));
    outcomes.push({ label, method, path, ...(sent === undefined ? {} : { sent: body.around ? body : sent }), status: response.status, headers, answer: await response.json(), frames: frames - before });
  }
  const failed = outcomes.filter(({ status }) => status === 500);
  assert.deepEqual(failed, []);
  const tables = (await database.run("SELECT table_name FROM information_schema.tables WHERE table_schema = 'omb_results' ORDER BY ALL", { connection: "bot" })).rows.length;
  const stored = JSON.parse(await readFile(join(root, "bots", "fixture-bot", "sheet.json"), "utf8"));
  process.stdout.write(JSON.stringify({ reference: "verification/upstream.lock", seed: SEED, outcomes, resultTables: tables, stored }, null, 1) + "\n");
} finally {
  server?.close();
  await engine.closeAll();
  await rm(root, { recursive: true, force: true });
}
