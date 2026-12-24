import assert from "node:assert/strict";
import { mkdir, mkdtemp, readFile, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { gzipSync } from "node:zlib";
import { importUpstream } from "./upstream-source.mjs";

const { createDataEngine } = await importUpstream("server/data/engine.ts");
const { DataSheetStore } = await importUpstream("server/data/sheet.ts");
const { dataRpc } = await importUpstream("server/data/rpc.ts");

const FILES = {
  "2024 Sales-Report.csv": "region,amount\nnorth,10\nsouth,20\nnorth,\n",
  "tabs.tsv": "a\tb\n1\tx\n2\ty\n",
  "events.jsonl": '{"id":1,"at":"2026-01-02"}\n{"id":2,"at":"2026-01-03"}\n',
  "notes.txt": "a;b\n1;2\n",
  "plain.csv": "1|x\n2|y\n",
  "broken.csv": "id,n\n1,2\n2,3,4\n3,4\n",
  "table.unknown": "x",
  "noextension": "x",
  "mixed/one.csv": "id,name\n1,a\n",
  "mixed/deep/TWO.CSV": "id,name\n2,b\n",
  "mixed/three.json": '[{"k":"v"}]',
  "mixed/skip.md": "# no\n",
  "named/a.csv": "id,filename\n1,kept-a\n",
  "named/b.csv": "id,filename\n2,kept-b\n",
  "empty/readme.md": "nothing to load\n",
};
const GZIPPED = { "packed.csv.gz": "id\n7\n8\n" };
const CASES = [
  ["csv", { source: "2024 Sales-Report.csv" }],
  ["tsv", { source: "tabs.tsv", name: "tabbed" }],
  ["jsonl", { source: "events.jsonl" }],
  ["txt", { source: "notes.txt", options: { delimiter: ";" } }],
  ["gzip", { source: "./packed.csv.gz" }],
  ["options", { source: "plain.csv", options: { header: false, delimiter: "|", all_varchar: true, sample_size: 10 } }],
  ["kind", { source: "table.unknown", kind: "csv" }],
  ["replaced", { source: "tabs.tsv", name: "tabbed" }],
  ["kept beside", { source: "tabs.tsv", name: "tabbed", replace: false }],
  ["ignored rows", { source: "broken.csv", options: { ignore_errors: true } }],
  ["folder", { source: "mixed" }],
  ["glob", { source: "mixed/*.csv", name: "globbed" }],
  ["own filename column", { source: "named" }],
  ["missing", { source: "nowhere.csv" }],
  ["no reader", { source: "table.unknown", name: "x" }],
  ["no extension", { source: "noextension" }],
  ["empty folder", { source: "empty" }],
  ["glob without a type", { source: "mixed/*" }],
  ["glob without a match", { source: "mixed/*.parquet" }],
  ["bad arguments", { source: "tabs.tsv", name: "not a name" }],
];

const root = await realpath(await mkdtemp(join(tmpdir(), "omb-data-load-oracle-")));
const engine = createDataEngine({ dataDir: root, botFolder: (id) => join(root, "bots", id), env: {} });
try {
  const cwd = join(root, "work");
  for (const [name, content] of [...Object.entries(FILES), ...Object.entries(GZIPPED).map(([name, text]) => [name, gzipSync(text)])]) {
    await mkdir(dirname(join(cwd, name)), { recursive: true });
    await writeFile(join(cwd, name), content);
  }
  const folder = join(root, "bots", "fixture-bot");
  await mkdir(folder, { recursive: true });
  const database = await engine.forBot("fixture-bot");
  const missing = () => { throw new Error("chart fixture is not mounted"); };
  const context = {
    database, cwd, exportRoots: () => [folder], signal: new AbortController().signal, compileChart: missing, validateVegaLite: missing, renderer: {}, assertActive() {},
    sheet: new DataSheetStore({ botId: "fixture-bot", dir: folder, dropResult: (name) => database.dropResult(name) }),
  };
  const outcomes = [];
  for (const [label, args] of CASES) {
    const result = await dataRpc({ method: "tools/call", params: { name: "data_load", arguments: args } }, context);
    const rows = {};
    for (const table of result.structuredContent?.tables ?? []) {
      rows[table.name] = (await database.run(`SELECT * FROM "${table.name}" ORDER BY ALL`, { connection: "bot" })).rows;
    }
    outcomes.push({ label, args, result, rows });
  }
  assert.equal(outcomes.filter(({ result }) => !result.isError).length, 13, JSON.stringify(outcomes.map(({ label, result }) => [label, result.isError, result.content?.[0]?.text?.slice(0, 200)])));
  const { sources } = JSON.parse(await readFile(join(folder, "sheet.json"), "utf8"));
  const fixture = { reference: "verification/upstream.lock", files: FILES, gzipped: Object.keys(GZIPPED).map((name) => [name, gzipSync(GZIPPED[name]).toString("base64")]), outcomes, sources };
  // A cut sample or a quoted statement can hold part of the folder's path, which is this machine's.
  const outside = new RegExp(`${dirname(root).split("/").slice(0, 3).join("/")}/[^'"\\s\\\\]*`, "g");
  process.stdout.write(JSON.stringify(fixture, null, 2).replaceAll(cwd, "<work>").replace(outside, "<path>") + "\n");
} finally {
  await engine.closeAll();
  await rm(root, { recursive: true, force: true });
}
