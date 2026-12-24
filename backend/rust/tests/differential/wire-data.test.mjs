import assert from "node:assert/strict";
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { readFile, readdir } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { importUpstream } from "../../../../verification/upstream-source.mjs";
import { fixture, request } from "./bot-move-rest-harness.mjs";
import { SERVERS, callers, fetchBoth, view } from "./cloud-send-callers.mjs";
import { both as rigBoth, bot as rigBot, call } from "./agents-rig.mjs";

// These tests need an OMB_RUST_BIN built with `--features data`: the first one fails on any other build.
const json = (value) => JSON.stringify(value);
const refused = ({ status }) => status === 401 || status === 403;
const HOME = mkdtempSync(join(tmpdir(), "omb-data-home-"));
process.env.OMB_TEST_HOME = HOME;
process.once("exit", () => rmSync(HOME, { recursive: true, force: true }));

const MOMENTS = new Set(["elapsedMs", "createdAt", "updatedAt", "at", "startedAt", "finishedAt", "durationMs"]);
/** Times and the random names of result tables replaced; every other field is compared. */
const masked = (value) => {
  if (Array.isArray(value)) return value.map(masked);
  if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([key, inner]) => [key, MOMENTS.has(key) && typeof inner === "number" ? "<ms>" : masked(inner)]));
  return typeof value === "string" ? value.replace(/\b(?:r|result|data)_[0-9a-f]{6,}\b/g, "<result>").replace(/\d{4}-\d\d-\d\dT[\d:.]+Z/g, "<time>") : value;
};
const seen = (side, answer) => ({ ...view(side, answer), body: masked(view(side, answer).body) });

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`data routes, format ${format}, ${server}: every caller is answered as pinned Node answers it`, { timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: ["one", "two"], config, rustEnv: { HOME } });
    const [node, rust] = found.sides;
    const bot = found.live.ids.one;
    const base = `/api/bots/${bot}/data`;
    const SERVED = [
      ["GET", base], ["GET", `${base}/`], ["GET", `/api/bots/nobody/data`], ["POST", `${base}/page`, json({ table: "none", offset: 0, limit: 5 })],
      ["POST", `${base}/page`, "{}"], ["POST", `${base}/page`, "["], ["POST", `/api/bots/nobody/data/page`, "{}"],
      ["GET", `${base}/cards/c_1/image`], ["GET", `${base}/cards/c_x/image`], ["GET", `${base}/cards/c_1`],
      ["POST", `${base}/run`, json({ sql: "SELECT 1 AS one, 'a' AS two", title: "One" })], ["GET", base],
      ["POST", `${base}/page`, json({ cardId: "c_1", offset: 0, limit: 5 })], ["POST", `${base}/run`, json({ sql: "SELEKT" })],
      ["POST", `${base}/run`, json({ sql: "DROP TABLE x" })], ["POST", `${base}/run`, "{}"], ["POST", `${base}/run`, "["],
      ["POST", `${base}/export`, json({ id: "c_1", format: "csv" })], ["POST", `${base}/export`, "{}"],
      ["POST", `${base}/cancel`, json({ cardId: "c_1" })], ["POST", `${base}/cancel`, "{}"],
      ["PATCH", `${base}/cards/c_1`, json({ title: "Renamed" })], ["DELETE", `${base}/cards/c_9`], ["DELETE", `${base}/cards/c_1`], ["GET", base],
      ["PUT", base, "{}"], ["DELETE", base], ["POST", base, "{}"], ["GET", `${base}/page`], ["GET", `${base}/nothing`], ["POST", `${base}/load`, "{}"],
    ];
    // What this server refuses whole: its answer is a 503 that names the gap, and nothing was run or changed.
    const GAPS = [
      ["POST", `${base}/run`, json({ kind: "chart", sql: "SELECT 1 AS a, 2 AS b", vegaLite: { mark: "bar", encoding: { x: { field: "a", type: "quantitative" } } } })],
      ["GET", `${base}/cards/c_2/image`],
    ];
    let compared = 0;
    let refusals = 0;
    for (const caller of found.who) {
      for (const [method, path, body] of SERVED) {
        const [theirs, ours] = await fetchBoth(found, caller, method, path, body);
        assert.deepEqual(seen(rust, ours), seen(node, theirs), `${caller} ${method} ${path}`);
        compared++;
        if (refused(theirs)) refusals++;
      }
      for (const [method, path, body] of GAPS) {
        const [theirs, ours] = await fetchBoth(found, caller, method, path, body);
        if (refused(theirs)) {
          assert.deepEqual(seen(rust, ours), seen(node, theirs), `${caller} ${method} ${path}`);
          refusals++;
        } else if (JSON.stringify(seen(rust, ours)) !== JSON.stringify(seen(node, theirs))) {
          assert.equal(ours.status, 503, `${caller} ${method} ${path}: a gap is refused whole (${ours.status})`);
          assert.match(ours.bytes.toString(), /not been ported/, `${caller} ${method} ${path}`);
        }
        compared++;
      }
    }
    assert.ok(compared > 250 && refusals > 40, `${compared} compared, ${refusals} refused`);
  });
}

/** The tool result's text repeats the run time and spells out the turn's own folders and bot id. */
const inTurn = (value) => {
  if (Array.isArray(value)) return value.map(inTurn);
  if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([key, inner]) => [key, inTurn(inner)]));
  return typeof value === "string"
    ? value.replace(/(?:\/private)?\/var\/folders\/[^"\s]*?\/omb-agents-(?:rust|node)-\w+\/workspace/g, "<dir>").replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, "<id>").replace(/"elapsedMs":\d+/g, '"elapsedMs":0')
    : value;
};

const dataToken = async (rigged) => {
  const { mcpServers } = JSON.parse(await readFile(join(rigged.dir, "..", "capture", "mcp.json"), "utf8"));
  assert.ok(mcpServers.data, `the turn mounts the data tools: ${Object.keys(mcpServers)}`);
  return Object.values(mcpServers.data.env).find((value) => typeof value === "string" && !value.startsWith("http") && value.length > 20);
};
const rpc = (rigged, token, name, args) => fetch(`${rigged.server.url}/api/internal/data/mcp`, {
  method: "POST", headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
  body: json({ method: "tools/call", params: { name, arguments: args } }),
}).then(async (response) => ({ status: response.status, body: inTurn(masked(JSON.parse(await response.text()))) }));

test("data_show and data_export in a turn: the same answers, the card posted into the chat, the file in the bot's folder", { timeout: 600_000 }, async (t) => {
  const { node, rust } = await rigBoth(t, { bots: [rigBot("asker")] }, async (rigged) => {
    const { bot, thread } = rigged.ids.asker;
    const token = await dataToken(rigged);
    const out = [];
    const as = async (label, name, args) => out.push([label, await rpc(rigged, token, name, args)]);
    await as("show", "data_show", { kind: "table", sql: "SELECT 1 AS one, 'a' AS two UNION ALL SELECT 2, 'b'", title: "Two rows" });
    await as("show again", "data_show", { id: "c_1", title: "Renamed" });
    await as("show a bad one", "data_show", { kind: "table", sql: "SELEKT" });
    await as("export", "data_export", { id: "c_1", format: "csv" });
    await as("export again", "data_export", { id: "c_1", format: "csv" });
    await as("export outside", "data_export", { id: "c_1", format: "csv", path: "/etc/omb-no.csv" });
    const messages = (await call(rigged.server, "GET", `/api/threads/${thread}/messages?limit=50`)).body.messages;
    const posted = messages.filter((message) => message.dataResult).map((message) => inTurn(masked(message)));
    const sheet = (await call(rigged.server, "GET", `/api/bots/${bot}/data`)).body;
    const exported = await readdir(join(rigged.dir, "workspaces", bot)).catch(() => []);
    const csv = await Promise.all(exported.filter((name) => name.endsWith(".csv")).map((name) => readFile(join(rigged.dir, "workspaces", bot, name), "utf8")));
    return { out, posted, seen: messages.map((message) => [message.kind, message.role, Object.keys(message)]), sheet: inTurn(masked(sheet)), exported: exported.filter((name) => name.endsWith(".csv")).length, csv };
  });
  assert.deepEqual(rust.out, node.out);
  assert.ok(node.posted.length >= 1, `Node posts the shown card: ${JSON.stringify(node.seen)} ${JSON.stringify(node.out)}`);
  const ownFields = (messages) => messages.map((message) => Object.fromEntries(Object.entries(message).filter(([key]) => !["id", "parentId", "turnId", "itemId", "requestMessageId"].includes(key))));
  assert.deepEqual(ownFields(rust.posted), ownFields(node.posted));
  assert.deepEqual(rust.sheet, node.sheet);
  assert.equal(rust.exported, node.exported);
  assert.deepEqual(rust.csv, node.csv);
});

async function files(dir, bot) {
  const out = {};
  const walk = async (rel) => {
    for (const entry of await readdir(join(dir, rel), { withFileTypes: true }).catch(() => [])) {
      const path = join(rel, entry.name);
      if (entry.isDirectory()) await walk(path);
      else if (entry.isFile()) out[path] = entry.name === "sheet.json" ? masked(JSON.parse(await readFile(join(dir, path), "utf8"))) : "<file>";
    }
  };
  await walk(join("bots", bot));
  return out;
}

for (const format of [2, 3]) {
  test(`data writes, format ${format}: the same files, each server opens the other's folder, frozen, restarted, backed up and deleted`, { timeout: 900_000 }, async (t) => {
    const live = await fixture(t, format, { names: ["one", "two"], rustEnv: { HOME } });
    const [one, two] = [live.ids.one, live.ids.two];
    const ask = (side, method, path, body) => request(side.url, path, {
      method, headers: { "content-type": "application/json", ...live.ownerHeaders(side.url) }, ...(body === undefined ? {} : { body: json(body) }),
    });
    const sides = () => [live.live.node, live.live.rust];
    const both = async (method, path, body) => {
      const [theirs, ours] = await Promise.all(sides().map((side) => ask(side, method, path, body)));
      assert.deepEqual(masked(ours.body), masked(theirs.body), `${method} ${path}`);
      assert.equal(ours.status, theirs.status, `${method} ${path}`);
      return theirs;
    };
    for (const bot of [one, two]) {
      assert.equal((await both("POST", `/api/bots/${bot}/data/run`, { sql: "SELECT range AS n FROM range(5)", title: "Five" })).status, 200);
      await both("POST", `/api/bots/${bot}/data/page`, { cardId: "c_1", offset: 0, limit: 10 });
    }
    const same = async () => {
      for (const bot of [one, two]) {
        const [theirs, ours] = await Promise.all(sides().map((side) => files(side.dir, bot)));
        assert.deepEqual(Object.keys(ours).sort(), Object.keys(theirs).sort(), "the same files");
        assert.ok(Object.keys(theirs).some((path) => path.endsWith("sheet.json")), Object.keys(theirs).join());
      }
    };
    await same();
    assert.equal((await both("POST", "/api/move/freeze", { cloud: "https://omb-t-1.fly.dev" })).status, 200);
    for (const [method, path, body] of [
      ["POST", `/api/bots/${one}/data/run`, { sql: "SELECT 1" }], ["DELETE", `/api/bots/${one}/data/cards/c_1`], ["POST", `/api/bots/${one}/data/export`, { id: "c_1", format: "csv" }],
      ["POST", `/api/bots/${one}/data/cancel`, { cardId: "c_1" }],
    ]) assert.equal((await both(method, path, body)).status, 409, `${method} ${path}`);
    assert.equal((await both("GET", `/api/bots/${one}/data`)).status, 200);
    await both("POST", `/api/bots/${one}/data/page`, { cardId: "c_1", offset: 0, limit: 10 });
    await both("DELETE", "/api/move/freeze", {});
    await both("POST", `/api/bots/${one}/data/run`, { sql: "SELECT 2 AS m", title: "Second" });
    await live.reboot();
    await both("GET", `/api/bots/${one}/data`);
    await both("POST", `/api/bots/${one}/data/page`, { cardId: "c_2", offset: 0, limit: 10 });
    await live.cross();
    await both("GET", `/api/bots/${one}/data`);
    await both("POST", `/api/bots/${one}/data/page`, { cardId: "c_1", offset: 0, limit: 10 });
    assert.equal((await both("DELETE", `/api/bots/${two}`)).status, 200);
    for (const side of sides()) assert.equal(existsSync(join(side.dir, "bots", two)), false, `${side.dir}: the deleted bot's database is gone`);
    assert.equal((await both("GET", `/api/bots/${one}/data`)).status, 200);
  });
}

test("data runs cut off by kill -9 leave a whole sheet and a readable database, and both servers open the folder", { timeout: 300_000 }, async (t) => {
  const live = await fixture(t, 3, { names: ["one"], rustEnv: { HOME } });
  const bot = live.ids.one;
  const rust = live.live.rust;
  const headers = { "content-type": "application/json", ...live.ownerHeaders(rust.url) };
  let answered = 0;
  const sent = Array.from({ length: 40 }, (_, index) => fetch(`${rust.url}/api/bots/${bot}/data/run`, {
    method: "POST", headers, body: json({ sql: `SELECT ${index} AS n, repeat('x', 1000) AS pad FROM range(2000)`, title: `Run ${index}` }),
  }).then(() => { answered++; }, () => {}));
  const { waitFor } = await import("../../../../companion/test/e2e/wait.ts");
  await waitFor(() => answered >= 3, 30_000);
  rust.child.kill("SIGKILL");
  await Promise.all(sent);
  const sheet = JSON.parse(await readFile(join(rust.dir, "bots", bot, "sheet.json"), "utf8"));
  assert.ok(Array.isArray(sheet.cards), "the sheet on disk is whole");
  const asked = async (side) => masked((await request(side.url, `/api/bots/${bot}/data`, { headers: live.ownerHeaders(side.url) })).body);
  await live.cross();
  const theirs = await asked(live.live.node);
  const again = await live.startRust(rust.dir);
  try {
    assert.deepEqual(await asked(again), theirs, "both servers read the killed folder the same way");
    const page = (side) => request(side.url, `/api/bots/${bot}/data/page`, { method: "POST", headers: { "content-type": "application/json", ...live.ownerHeaders(side.url) }, body: json({ cardId: "c_1", offset: 0, limit: 3 }) });
    const [mine, theirsPage] = [await page(again), await page(live.live.node)];
    assert.deepEqual({ status: mine.status, body: masked(mine.body) }, { status: theirsPage.status, body: masked(theirsPage.body) });
  } finally {
    again.child.kill("SIGTERM");
    await new Promise((resolve) => again.child.once("exit", resolve));
  }
});

for (const format of [2, 3]) {
  test(`workspace backup, format ${format}: a bot's Data folder is in it, as on pinned Node`, { timeout: 900_000 }, async (t) => {
    const { stageWorkspaceBackup } = await importUpstream("server/workspace-backup.ts");
    const found = await callers(t, format, { names: ["one"], config: () => ({}), rustEnv: { HOME } });
    const bot = found.live.ids.one;
    const PASSWORD = "correct horse battery";
    await Promise.all(found.sides.map((side, i) => found.ask(side, i, "owner", "POST", `/api/bots/${bot}/data/run`, json({ sql: "SELECT 7 AS n", title: "Seven" }))));
    const tree = async (side, i) => {
      const made = await found.ask(side, i, "owner", "POST", "/api/workspace-backup/export", json({ password: PASSWORD, clientState: {} }));
      if (made.status !== 200) return { status: made.status, error: made.body.error };
      const file = await fetch(side.url + `/api/workspace-backup/download/${made.body.id}`, { headers: found.headers("owner", i) });
      const holder = mkdtempSync(join(tmpdir(), "omb-backup-data-"));
      t.after(() => rmSync(holder, { recursive: true, force: true }));
      const archive = join(holder, "in.ombbackup");
      writeFileSync(archive, Buffer.from(await file.arrayBuffer()));
      const staged = await stageWorkspaceBackup(holder, archive, { password: PASSWORD, currentAppVersion: "9.9.9" });
      return { status: 200, files: Object.keys(await files(join(holder, ".backups", staged.id, "staged", "data"), bot)).sort() };
    };
    const [theirs, ours] = await Promise.all(found.sides.map((side, i) => tree(side, i)));
    assert.deepEqual(ours, theirs);
    assert.equal(theirs.status, 200, JSON.stringify(theirs));
  });
}
