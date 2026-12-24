import assert from "node:assert/strict";
import { mkdir, mkdtemp, readdir, readFile, realpath, rm } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { importUpstream } from "./upstream-source.mjs";

const { compileChart } = await importUpstream("server/data/chart-compiler.ts");
const { createDataEngine } = await importUpstream("server/data/engine.ts");
const { DataSheetRegistry } = await importUpstream("server/data/sheet.ts");
const { dataRpc } = await importUpstream("server/data/rpc.ts");
const { json, readBody } = await importUpstream("server/harness/http.ts");
const { dispatchRoutes } = await importUpstream("server/routes/table.ts");
const { createDataRoutes } = await importUpstream("server/data/routes.ts");

const COLUMNS = [
  { name: "region", type: "VARCHAR" },
  { name: "amount", type: "DOUBLE" },
  { name: "qty", type: "INTEGER" },
  { name: "day", type: "DATE" },
  { name: "at", type: "TIMESTAMP" },
  { name: "ok", type: "BOOLEAN" },
  { name: "tags", type: "VARCHAR[]" },
  { name: "Region Name", type: "VARCHAR" },
  { name: "price", type: "DECIMAL(10,2)" },
];
/** [label, spec, from]; from defaults to the table "sales". */
const SPECS = [
  ["bar by category", { type: "bar", x: "region", y: "amount" }],
  ["bar counted", { type: "bar", x: "region" }],
  ["bar sorted down by y, limit", { type: "bar", x: "Region Name", y: "amount", agg: "avg", sort: "-y", limit: 5 }],
  ["bar sorted down by x", { type: "bar", x: "region", sort: "-x" }],
  ["bar stacked by color", { type: "bar", x: "region", y: "qty", color: "ok" }],
  ["bar side by side", { type: "bar", x: "region", y: "qty", color: "ok", stack: false }],
  ["bar over a number", { type: "bar", x: "amount", bins: 12 }],
  ["bar over whole numbers", { type: "bar", x: "qty", y: "amount", agg: "max" }],
  ["bar over days", { type: "bar", x: "day", y: "amount", timeUnit: "month" }],
  ["bar over times, unit chosen", { type: "bar", x: "at" }],
  ["bar over booleans", { type: "bar", x: "ok", agg: "median", y: "price" }],
  ["bar over a list", { type: "bar", x: "tags" }],
  ["histogram", { type: "histogram", x: "amount" }],
  ["line raw series", { type: "line", x: "at", y: "amount" }],
  ["line raw series by color", { type: "line", x: "day", y: "qty", color: "region" }],
  ["area raw series", { type: "area", x: "at", y: "amount" }],
  ["line by week", { type: "line", x: "at", y: "amount", timeUnit: "week" }],
  ["line summed by day", { type: "line", x: "day", y: "amount", agg: "sum" }],
  ["line over numbers", { type: "line", x: "amount", y: "qty" }],
  ["area unstacked", { type: "area", x: "region", y: "qty", color: "ok", stack: false }],
  ["line unstacked", { type: "line", x: "region", y: "qty", color: "ok", stack: false }],
  ["pie", { type: "pie", x: "region", y: "amount" }],
  ["pie by name", { type: "pie", x: "region", sort: "x" }],
  ["pie sorted up", { type: "pie", x: "region", y: "qty", sort: "y", limit: 3 }],
  ["pie sorted by name down", { type: "pie", x: "ok", sort: "-x", agg: "count", y: "qty" }],
  ["scatter", { type: "scatter", x: "amount", y: "qty" }],
  ["scatter with color and size", { type: "scatter", x: "day", y: "amount", color: "region", size: "qty" }],
  ["scatter of text", { type: "scatter", x: "region", y: "Region Name" }],
  ["heatmap", { type: "heatmap", x: "region", color: "day" }],
  ["heatmap of numbers", { type: "heatmap", x: "amount", color: "qty", y: "price", agg: "avg", bins: 4, sort: "y" }],
  ["min of a date", { type: "bar", x: "region", y: "day", agg: "min" }],
  ["subquery source", { type: "bar", x: "region" }, " (SELECT * FROM sales WHERE qty > 1) "],
  ["qualified source", { type: "bar", x: "region" }, 'main."sales"'],
  ["bad source", { type: "bar", x: "region" }, "sales; DROP TABLE sales"],
  ["missing column", { type: "bar", x: "regon" }],
  ["missing y", { type: "bar", x: "region", y: "Amount" }],
  ["empty x", { type: "bar", x: "" }],
  ["agg needs y", { type: "bar", x: "region", agg: "sum" }],
  ["avg of text", { type: "bar", x: "region", y: "region", agg: "avg" }],
  ["max of text", { type: "bar", x: "region", y: "tags", agg: "max" }],
  ["size on a bar", { type: "bar", x: "region", size: "qty" }],
  ["pie with color", { type: "pie", x: "region", color: "ok" }],
  ["scatter without y", { type: "scatter", x: "amount" }],
  ["scatter with text size", { type: "scatter", x: "amount", y: "qty", size: "region" }],
  ["heatmap without color", { type: "heatmap", x: "region" }],
  ["unknown type", { type: "donut", x: "region" }],
  ["bad agg", { type: "bar", x: "region", agg: "mean" }],
  ["bad sort", { type: "bar", x: "region", sort: "z" }],
  ["bad time unit", { type: "bar", x: "day", timeUnit: "decade" }],
  ["fractional limit", { type: "bar", x: "region", limit: 2.5 }],
  ["limit too big", { type: "bar", x: "region", limit: 10001 }],
  ["bins zero", { type: "bar", x: "amount", bins: 0 }],
  ["stack not a flag", { type: "bar", x: "region", stack: "no" }],
];

const SEED = [
  "CREATE TABLE sales AS SELECT * FROM (VALUES ('north', 10.5::DOUBLE, 1, DATE '2026-01-02', TIMESTAMP '2026-01-02 03:00:00', true), ('south', 20, 2, DATE '2026-01-09', TIMESTAMP '2026-01-09 04:00:00', false), ('north', 7.25, 3, DATE '2026-02-01', TIMESTAMP '2026-02-01 05:00:00', true), ('east', 3, 2, DATE '2026-03-15', TIMESTAMP '2026-03-15 06:30:00', NULL), ('west', NULL, 5, NULL, NULL, false), ('south', 1, 1, DATE '2026-03-16', TIMESTAMP '2026-03-16 07:00:00', true)) t(region, amount, qty, day, seen, ok)",
  "CREATE TABLE dense AS SELECT range AS a, (range * 7919) % 300000 AS b FROM range(300000)",
];
/** [label, tool, arguments] for the bot's MCP calls, in order. */
const TOOLS = [
  ["show: table from SQL", "data_show", { kind: "table", sql: "SELECT region, amount FROM sales ORDER BY ALL", title: "Sales" }],
  ["show: table from a table", "data_show", { kind: "table", table: "SALES" }],
  ["show: table with a row limit", "data_show", { kind: "table", sql: "SELECT * FROM range(10)", limit: 3 }],
  ["show: bar chart", "data_show", { kind: "chart", table: "sales", chart: { type: "bar", x: "region", y: "amount" } }],
  ["show: line chart from SQL", "data_show", { kind: "chart", sql: "SELECT * FROM sales", chart: { type: "line", x: "seen", y: "amount" }, title: "Over time" }],
  ["show: pie", "data_show", { kind: "chart", table: "sales", chart: { type: "pie", x: "region" } }],
  ["show: scatter", "data_show", { kind: "chart", table: "sales", chart: { type: "scatter", x: "amount", y: "qty", color: "region" } }],
  ["show: heatmap", "data_show", { kind: "chart", table: "sales", chart: { type: "heatmap", x: "region", color: "qty" } }],
  ["show: histogram", "data_show", { kind: "chart", sql: "SELECT range::DOUBLE AS v FROM range(100)", chart: { type: "histogram", x: "v", bins: 10 } }],
  ["show: no reduction needed", "data_show", { kind: "chart", sql: "SELECT 'a' AS k, 1 AS n", chart: { type: "bar", x: "k", y: "n" } }],
  ["show: edit a chart's SQL", "data_show", { id: "c_4", sql: "SELECT * FROM sales WHERE region <> 'west'" }],
  ["show: edit a chart's spec", "data_show", { id: "c_4", table: "sales", chart: { type: "bar", x: "region", agg: "count" } }],
  ["show: chart becomes a table", "data_show", { id: "c_5", kind: "table", sql: "SELECT * FROM sales WHERE qty < 3" }],
  ["show: table becomes a chart", "data_show", { id: "c_1", kind: "chart", sql: "SELECT * FROM sales", chart: { type: "bar", x: "region", y: "amount" } }],
  ["show: too many marks", "data_show", { kind: "chart", table: "dense", chart: { type: "heatmap", x: "a", color: "b", bins: 500 } }],
  ["show: missing column", "data_show", { kind: "chart", table: "sales", chart: { type: "bar", x: "regon" } }],
  ["show: failed edit keeps the chart", "data_show", { id: "c_6", table: "sales", chart: { type: "pie", x: "region", color: "ok" } }],
  ["show: no kind", "data_show", { sql: "SELECT 1" }],
  ["show: both sql and table", "data_show", { kind: "table", sql: "SELECT 1", table: "sales" }],
  ["show: neither", "data_show", { kind: "table" }],
  ["show: chart without a spec", "data_show", { kind: "chart", table: "sales" }],
  ["show: table with a spec", "data_show", { kind: "table", table: "sales", chart: { type: "bar", x: "region" } }],
  ["show: write", "data_show", { kind: "table", sql: "DELETE FROM sales" }],
  ["show: missing table", "data_show", { kind: "table", table: "sails" }],
  ["show: missing card", "data_show", { id: "c_99", sql: "SELECT 1" }],
  ["show: edit without a source", "data_show", { id: "c_4" }],
  ["show: bad spec shape", "data_show", { kind: "chart", table: "sales", chart: { type: "bar" } }],
  ["describe: latest", "data_describe", {}],
  ["describe: a chart", "data_describe", { id: "c_4" }],
  ["export: table as csv", "data_export", { table: "sales", format: "csv" }],
  ["export: same name again", "data_export", { table: "sales", format: "csv" }],
  ["export: card as parquet", "data_export", { id: "c_4", format: "parquet" }],
  ["export: SELECT into a folder", "data_export", { sql: "SELECT region, count(*) AS n FROM sales GROUP BY ALL ORDER BY ALL", format: "csv", path: "sub" }],
  ["export: SELECT to a named file", "data_export", { sql: "SELECT 1 AS one", format: "csv", path: "named-file" }],
  ["export: into the second folder", "data_export", { sql: "SELECT 2 AS two", format: "csv", path: "<work>/out.csv" }],
  ["export: outside the folders", "data_export", { table: "sales", format: "csv", path: "<root>/elsewhere.csv" }],
  ["export: through ..", "data_export", { table: "sales", format: "csv", path: "../escape.csv" }],
  ["export: a write", "data_export", { sql: "DROP TABLE sales", format: "csv" }],
  ["export: two sources", "data_export", { table: "sales", id: "c_1", format: "csv" }],
  ["export: no source", "data_export", { format: "csv" }],
  ["export: missing card", "data_export", { id: "c_99", format: "csv" }],
  ["export: missing table", "data_export", { table: "sails", format: "parquet" }],
  ["export: png of a table card", "data_export", { id: "c_2", format: "png" }],
  ["export: svg without a card", "data_export", { table: "sales", format: "svg" }],
  ["export: bad format", "data_export", { table: "sales", format: "pdf" }],
];
const page = { offset: 0, limit: 10 };
/** [label, method, path under the bot's data, body] for the Data tab, after the tools. */
const ROUTES = [
  ["run: new chart", "POST", "/run", { sql: "SELECT * FROM sales", chart: { type: "bar", x: "region", y: "qty" }, title: "Qty" }],
  ["page: chart card", "POST", "/page", { cardId: "c_13", ...page }],
  ["run: chart card keeps its spec", "POST", "/run", { cardId: "c_13", sql: "SELECT * FROM sales WHERE qty > 1" }],
  ["run: live chart edit", "POST", "/run", { cardId: "c_13", sql: "SELECT * FROM sales", live: true, chart: { type: "pie", x: "region", y: "qty" } }],
  ["run: chart with a missing column", "POST", "/run", { sql: "SELECT * FROM sales", chart: { type: "line", x: "nope" } }],
  ["run: failed live chart edit", "POST", "/run", { cardId: "c_13", sql: "SELECT * FROM sales", live: true, chart: { type: "scatter", x: "amount" } }],
  ["run: table card", "POST", "/run", { sql: "SELECT 5 AS five" }],
  ["export: table card as csv", "POST", "/export", { cardId: "c_15", format: "csv" }],
  ["export: table as parquet", "POST", "/export", { table: "sales", format: "parquet" }],
  ["export: png of a table card", "POST", "/export", { cardId: "c_15", format: "png" }],
  ["export: nothing named", "POST", "/export", { format: "csv" }],
  ["export: missing card", "POST", "/export", { cardId: "c_99", format: "csv" }],
  ["image: table card", "GET", "/cards/c_15/image"],
  ["sheet", "GET", ""],
];

const root = await realpath(await mkdtemp(join(tmpdir(), "omb-data-charts-oracle-")));
const engine = createDataEngine({ dataDir: root, botFolder: (id) => join(root, "bots", id), env: {} });
const mask = (value) => value === undefined ? null : JSON.parse(JSON.stringify(value).replaceAll(root, "<root>"));
let server;
try {
  const compiled = SPECS.map(([label, spec, from = "sales"]) => {
    try {
      return { label, spec, from, compiled: compileChart(spec, COLUMNS, from) };
    } catch (error) {
      return { label, spec, from, error: error.error ?? String(error) };
    }
  });
  const folder = join(root, "bots", "fixture-bot");
  const cwd = join(root, "work");
  const exports = join(root, "exports");
  for (const dir of [folder, cwd, exports]) await mkdir(dir, { recursive: true });
  const database = await engine.forBot("fixture-bot");
  for (const sql of SEED) await database.run(sql, { connection: "panel" });
  let frames = 0;
  const sheets = new DataSheetRegistry({ broadcast: () => { frames++; }, dropResult: (_bot, name) => database.dropResult(name), dir: (id) => join(root, "bots", id) });
  const unmounted = () => { throw new Error("not mounted"); };
  const exportRoots = () => [exports, cwd];
  const context = {
    database, cwd, exportRoots, signal: new AbortController().signal, compileChart, validateVegaLite: unmounted, renderer: {}, assertActive() {},
    sheet: sheets.for("fixture-bot"),
  };
  const tools = [];
  const files = async (result) => {
    const path = result.structuredContent?.path;
    if (!path || result.isError) return undefined;
    if (path.endsWith(".csv")) return await readFile(path, "utf8");
    return (await database.run(`SELECT * FROM read_parquet('${path}')`, { connection: "panel" })).rows;
  };
  for (const [label, name, raw] of TOOLS) {
    const args = JSON.parse(JSON.stringify(raw).replaceAll("<work>", cwd).replaceAll("<root>", root));
    const before = frames;
    const result = await dataRpc({ method: "tools/call", params: { name, arguments: args } }, context);
    tools.push({ label, name, args: raw, result: mask(result), file: mask(await files(result)), frames: frames - before });
  }
  const routes = [createDataRoutes({ bot: (id) => (id === "fixture-bot" ? { id } : undefined), engine, sheets, compileChart, validateVegaLite: unmounted, renderer: {}, exportRoots })];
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
  for (const [label, method, path, body] of ROUTES) {
    const before = frames;
    const response = await fetch(`http://127.0.0.1:${server.address().port}/api/bots/fixture-bot/data${path}`, { method, body: body === undefined ? undefined : JSON.stringify(body) });
    const answer = await response.json();
    outcomes.push({ label, method, path, ...(body === undefined ? {} : { body }), status: response.status, answer: mask(answer), file: mask(await files({ structuredContent: answer })), frames: frames - before });
  }
  assert.deepEqual(outcomes.filter(({ status }) => status === 500), []);
  const resultTables = (await database.run("SELECT table_name FROM information_schema.tables WHERE table_schema = 'omb_results' ORDER BY ALL", { connection: "bot" })).rows.map((row) => row[0]);
  const exported = { exports: (await readdir(exports, { recursive: true })).sort(), work: (await readdir(cwd, { recursive: true })).sort() };
  await engine.deleteBot("fixture-bot");
  sheets.delete("fixture-bot");
  const leftAfterDelete = (await readdir(folder)).sort();
  process.stdout.write(JSON.stringify({ reference: "verification/upstream.lock", columns: COLUMNS, seed: SEED, compiled, tools, outcomes, resultTables, exported, leftAfterDelete }, null, 1) + "\n");
} finally {
  server?.close();
  await engine.closeAll();
  await rm(root, { recursive: true, force: true });
}
