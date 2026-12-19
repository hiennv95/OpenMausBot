import assert from "node:assert/strict";
import { mkdir, mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { importUpstream } from "./upstream-source.mjs";

const root = await mkdtemp(join(tmpdir(), "omb-data-read-oracle-"));
const { createDataEngine } = await importUpstream("server/data/engine.ts");
const { DataSheetStore } = await importUpstream("server/data/sheet.ts");
const { dataRpc } = await importUpstream("server/data/rpc.ts");
const engine = createDataEngine({ dataDir: root, botFolder: (id) => join(root, "bots", id), env: {} });
const outcomes = [];
try {
  const folder = join(root, "bots", "fixture-bot");
  await mkdir(folder, { recursive: true });
  const database = await engine.forBot("fixture-bot");
  await database.run("CREATE TABLE sales AS SELECT * FROM (VALUES ('north', 10), ('south', 20), ('north', NULL)) t(region, amount)", { connection: "panel" });
  let active = true, checks = 0;
  const context = {
    database,
    sheet: new DataSheetStore({ botId: "fixture-bot", dir: folder, dropResult: (name) => database.dropResult(name) }),
    cwd: folder,
    exportRoots: () => [folder],
    signal: new AbortController().signal,
    compileChart: () => { throw new Error("chart fixture is not mounted"); },
    validateVegaLite: () => { throw new Error("chart fixture is not mounted"); },
    renderer: {},
    assertActive: () => { checks++; assert.ok(active, "fixture turn ended"); },
  };
  for (const [label, name, args] of [
    ["tables", "data_describe", {}],
    ["schema", "data_describe", { target: "sales" }],
    ["read", "data_sql", { sql: "SELECT region, sum(amount)::INTEGER AS total FROM sales GROUP BY ALL ORDER BY region", limit: 10 }],
    ["denied-write", "data_sql", { sql: "DELETE FROM sales" }],
    ["denied-external", "data_sql", { sql: "SELECT * FROM read_csv('/omb-fixture-no-such-grant.csv')" }],
  ]) {
    const body = { method: "tools/call", params: { name, arguments: args } };
    const result = await dataRpc(body, context);
    if (label.startsWith("denied-")) assert.equal(result.isError, true, label);
    else assert.notEqual(result.isError, true, `${label}: ${JSON.stringify(result)}`);
    outcomes.push({ label, body, result });
  }
  assert.equal(outcomes[0].result.structuredContent.tables[0].rowCount, 3);
  assert.equal(outcomes[1].result.structuredContent.columns[0].name, "region");
  assert.deepEqual(outcomes[2].result.structuredContent.rows, [["north", 10], ["south", 20]]);
  assert.equal(outcomes[2].result.structuredContent.table, "omb_results.q_1");
  assert.equal(outcomes[3].result.structuredContent.code, "write_refused");
  active = false;
  await assert.rejects(dataRpc({ method: "tools/call", params: { name: "data_describe", arguments: {} } }, context), /fixture turn ended/);
  assert.ok(checks >= 8);
  process.stdout.write(JSON.stringify({ reference: "verification/upstream.lock", outcomes }, null, 2) + "\n");
} finally {
  await engine.closeAll();
  await rm(root, { recursive: true, force: true });
}
