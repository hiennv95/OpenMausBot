import assert from "node:assert/strict";
import { once } from "node:events";
import { readFile, readdir } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { SERVERS, callers, dirless, fetchBoth, view } from "./cloud-send-callers.mjs";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { importUpstream } from "../../../../verification/upstream-source.mjs";
import { fixture, request } from "./bot-move-rest-harness.mjs";
import { DatabaseSync } from "node:sqlite";
import { both as rigBoth, bot as rigBot, call } from "./agents-rig.mjs";

const json = (value) => JSON.stringify(value);
/** Rust never offers "Open the folder": its route is not served, so a client must not be shown the button. */
const MASKED = new Set(["canOpenHere"]);
const IDS = new Set(["id", "change", "revertOf"]);
const TIMES = new Set(["at", "updatedAt", "mtimeMs", "modifiedAt"]);

/** An answer with the fields that differ by design or by the moment masked, and the rest exactly as served. */
function masked(value, ids) {
  if (Array.isArray(value)) return value.map((inner) => masked(inner, ids));
  if (value && typeof value === "object") {
    return Object.fromEntries(Object.entries(value).filter(([key]) => !MASKED.has(key)).map(([key, inner]) => [
      key, TIMES.has(key) && typeof inner === "number" ? "<ms>" : IDS.has(key) && typeof inner === "string" && /^[0-9a-z-]{8,}$/i.test(inner) ? ids(inner) : masked(inner, ids),
    ]));
  }
  return value;
}
const namer = () => { const seen = new Map(); return (id) => { if (!seen.has(id)) seen.set(id, `<id${seen.size}>`); return seen.get(id); }; };

const refused = ({ status }) => status >= 400 && status !== 404 && status !== 409 && status !== 413 && status !== 400;

for (const format of [2, 3]) {
  test(`memory routes, format ${format}: every caller is answered as pinned Node answers it`, { timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: ["one", "two"], config: SERVERS["one owner"] });
    const [node, rust] = found.sides;
    const bot = found.live.ids.one;
    const base = `/api/bots/${bot}/memory`;
    const SERVED = [
      ["GET", base], ["GET", `${base}/capacity`], ["GET", `${base}/file?path=MEMORY.md`], ["GET", `${base}/journal`], ["GET", `${base}/journal?limit=1`],
      ["GET", `${base}/file?path=memory/none.md`], ["GET", `${base}/file?path=../x`], ["GET", `/api/bots/nobody/memory`], ["GET", `${base}/thread/nothing`],
      ["PUT", `${base}/file`, json({ path: "memory/people.md", text: "# People\n- Ada\n" })],
      ["PUT", base, json({ text: "# Memory\nThe whole file.\n" })],
      ["PUT", `${base}/file`, "{}"], ["DELETE", `${base}/file?path=memory/people.md`], ["DELETE", `${base}/file?path=memory/none.md`],
      ["POST", `${base}/journal/nothing/revert`, "{}"], ["PUT", `/api/bots/nobody/memory`, json({ text: "x" })],
      ["GET", `${base}/mine`], ["GET", `${base}/mine/file`], ["PUT", `${base}/mine/file`, "{}"], ["POST", `${base}/mine`, "{}"],
      ["GET", `${base}/team`], ["POST", `${base}/team`, "{}"], ["DELETE", `${base}/team/x`], ["PUT", `${base}/team`, "{}"],
      ["POST", `${base}/reviewed`, "{}"], ["POST", base, "{}"], ["DELETE", base], ["GET", `${base}/nothing`], ["GET", `${base}/file/extra`],
    ];
    const UNPORTED = [
      ["GET", `${base}/upkeep`], ["POST", `${base}/tidy`, "{}"],       ["GET", "/api/profile/learned"], ["POST", "/api/profile/learned/x/remove", "{}"],
    ];
    let compared = 0;
    let refusals = 0;
    for (const caller of found.who) {
      for (const [method, path, body] of SERVED) {
        const [theirs, ours] = await fetchBoth(found, caller, method, path, body);
        const label = `${caller} ${method} ${path}`;
        const [a, b] = [view(node, theirs), view(rust, ours)];
        a.body = masked(a.body, namer());
        b.body = masked(b.body, namer());
        assert.deepEqual(b, a, label);
        compared++;
        if (refused(theirs)) refusals++;
      }
      {
        // Pinned Node's own route would start the file manager of this computer, so only its refusal is asked of it.
        const ours = await found.ask(rust, 1, caller, "POST", `${base}/open`, json({ target: "folder" }));
        const theirs = await found.ask(node, 0, caller, "POST", `${base}/tidy`, "{}");
        if (refused(theirs)) assert.deepEqual(ours, theirs, `${caller} open`);
        else assert.equal(ours.status, 501, `${caller} open`);
      }
      for (const [method, path, body] of UNPORTED) {
        const [theirs, ours] = await fetchBoth(found, caller, method, path, body);
        const label = `${caller} ${method} ${path}`;
        if (refused(theirs)) assert.deepEqual(view(rust, ours), view(node, theirs), label);
        else {
          assert.equal(ours.status, 501, label);
          assert.match(JSON.parse(ours.bytes.toString()).error, /not ported to the Rust backend/, label);
        }
        compared++;
      }
    }
    assert.ok(compared > 300 && refusals > 50, `${compared} compared, ${refusals} refused`);
  });
}

/** Every file of a bot's memory folder and its journal, read from a data folder. */
async function onDisk(dir, bot) {
  const out = {};
  const walk = async (base, rel = "") => {
    for (const entry of await readdir(join(base, rel), { withFileTypes: true }).catch(() => [])) {
      const path = join(rel, entry.name);
      if (entry.isDirectory()) await walk(base, path);
      else out[join(base, path).slice(dir.length)] = (await readFile(join(base, path), "utf8")).replace(/"(id|at|savedAt|change|revertOf)":("[^"]*"|\d+)/g, '"$1":"<x>"').replace(/modifiedAt[^,}]*/g, "");
    }
  };
  await walk(join(dir, "workspaces", bot));
  await walk(join(dir, "memory-journal"));
  return out;
}

for (const format of [2, 3]) {
  test(`memory writes, format ${format}: the same files, and each server opens the folder the other wrote`, { timeout: 900_000 }, async (t) => {
    const live = await fixture(t, format, { names: ["one"], arrange: 'store.createTask(bots.one, "Side chat", false);' });
    const bot = live.ids.one;
    const base = `/api/bots/${bot}/memory`;
    const ask = (side, method, path, body) => request(side.url, path, {
      method, headers: { "content-type": "application/json", ...live.ownerHeaders(side.url) }, ...(body === undefined ? {} : { body: json(body) }),
    });
    const same = (side, answer) => masked(dirless(side, answer), namer());
    const both = async (method, path, body) => {
      const [theirs, ours] = await Promise.all([live.live.node, live.live.rust].map((side) => ask(side, method, path, body)));
      assert.deepEqual(same(live.live.rust, ours), same(live.live.node, theirs), `${method} ${path}`);
      return theirs;
    };
    await both("PUT", `${base}/file`, { path: "memory/people.md", text: "# People\n- Ada Lovelace\n" });
    await both("PUT", `${base}/file`, { path: "memory/people.md", text: "# People\n- Ada\n- Grace\n", expectedHash: "stale" });
    await both("PUT", `${base}/file`, { path: "memory/people.md", text: "# People\n- Ada\n- Grace\n" });
    await both("PUT", base, { text: "# Memory\nSee people.\n" });
    await both("PUT", `${base}/file`, { path: "memory/big.md", text: "x".repeat(200_000) });
    await both("GET", `${base}/file?path=memory/people.md`);
    const journal = await both("GET", `${base}/journal`);
    assert.ok(journal.body.entries.length >= 3, "the journal has the writes");
    await both("DELETE", `${base}/file?path=memory/people.md`);
    const turned = (await both("GET", `${base}/journal`)).body.entries;
    const undo = (side) => ask(side, "GET", `${base}/journal`).then((answer) => answer.body.entries.find((entry) => entry.path === "memory/people.md" && entry.op === "delete") ?? answer.body.entries[0]);
    const [theirs, ours] = await Promise.all([live.live.node, live.live.rust].map(async (side) => ask(side, "POST", `${base}/journal/${(await undo(side)).id}/revert`, {})));
    assert.deepEqual(same(live.live.rust, ours), same(live.live.node, theirs), "revert");
    assert.ok(turned.length > 0);
    const listed = (await ask(live.live.node, "GET", "/api/bots?messages=0")).body;
    const record = (listed.bots ?? listed).find((one) => one.id === bot);
    assert.ok(record.tasks.length >= 2, "the bot has a side conversation");
    for (const thread of [record.threadId, ...record.tasks.map((task) => task.threadId)]) {
      await both("GET", `${base}/thread/${thread}`);
      await both("PUT", `${base}/thread/${thread}`, { text: `notes of ${record.tasks.some((task) => task.threadId === thread) ? "a task" : "the bot"}\n` });
      await both("GET", `${base}/thread/${thread}`);
      await both("DELETE", `${base}/thread/${thread}`);
    }
    const scoped = await Promise.all(record.tasks.map(async (task) => (await ask(live.live.node, "GET", `${base}/thread/${task.threadId}`)).body.scoped));
    assert.ok(scoped.includes(true) && scoped.includes(false), `one conversation is main and one is not: ${scoped}`);
    const [a, b] = await Promise.all([live.live.node.dir, live.live.rust.dir].map((dir) => onDisk(dir, bot)));
    assert.deepEqual(b, a, "the files on disk");
    assert.ok(Object.keys(a).some((path) => path.includes("memory-journal")) && Object.keys(a).some((path) => path.endsWith("people.md")));
    const folder = async (side) => ({
      // Files are listed newest first, and a copied folder gives each file the time of the copy.
      overview: ((overview) => ({ ...overview, topics: [...overview.topics].sort((a, b) => a.path.localeCompare(b.path)), logs: [...overview.logs].sort((a, b) => a.path.localeCompare(b.path)) }))(same(side, (await ask(side, "GET", base)).body)),
      file: (await ask(side, "GET", `${base}/file?path=memory/people.md`)).body,
      journal: same(side, (await ask(side, "GET", `${base}/journal`)).body),
    });
    const before = await Promise.all([live.live.node, live.live.rust].map(folder));
    assert.deepEqual(before[1], before[0]);
    await live.cross();
    const after = await Promise.all([live.live.node, live.live.rust].map(folder));
    assert.deepEqual(after[1], after[0], "each server reads the folder the other wrote");
    assert.deepEqual(after[1].file, before[0].file);
    await live.reboot();
    const rebooted = await Promise.all([live.live.node, live.live.rust].map(folder));
    assert.deepEqual(rebooted[1], rebooted[0], "after a restart");
    assert.deepEqual(rebooted[1].file, before[0].file);
  });
}

test("session_search scope memory finds what pinned Node finds, with the index in messages.db", { timeout: 300_000 }, async (t) => {
  const FILES = {
    "MEMORY.md": "# Memory\n- 2026-12-01 · Pricing is reviewed every quarter\n- 2026-12-02 · Zebra stripes are not for sale\n",
    "memory/pricing.md": "- 2026-12-03 · The pricing table lives in the shop\n- 2026-11-01 · Old pricing, until 2026-11-30\n  · until 2026-11-30\n",
    "memory/archive.md": "- 2025-01-01 · Archived pricing of the first year\n",
    "memory/猫.md": "- 2026-12-04 · 猫のabc 検索 テスト\n",
  };
  const queries = ["pricing", "zebra", "quarter", "archived", "猫", "猫のabc", "nothing-here", "AND OR *", "the shop", "stripes sale"];
  const { node, rust } = await rigBoth(t, { bots: [rigBot("asker")] }, async (rigged) => {
    const base = `/api/bots/${rigged.ids.asker.bot}/memory`;
    for (const [path, text] of Object.entries(FILES)) {
      const put = await call(rigged.server, "PUT", `${base}/file`, { path, text });
      assert.equal(put.status, 200, JSON.stringify(put.body));
    }
    const out = {};
    for (const query of queries) out[query] = await rigged.tools("session_search", { query, scope: "memory" });
    const put = await call(rigged.server, "PUT", `${base}/file`, { path: "memory/pricing.md", text: "- 2026-12-05 · A brand new zebra rule\n" });
    assert.equal(put.status, 200);
    out.changed = await rigged.tools("session_search", { query: "zebra", scope: "memory" });
    out.gone = await rigged.tools("session_search", { query: "shop", scope: "memory" });
    const removed = await call(rigged.server, "DELETE", `${base}/file?path=memory/archive.md`);
    assert.equal(removed.status, 200);
    out.removed = await rigged.tools("session_search", { query: "archived", scope: "memory" });
    out.all = await rigged.tools("session_search", { query: "pricing" });
    out.team = await rigged.tools("session_search", { query: "pricing", scope: "team" });
    const db = new DatabaseSync(join(rigged.dir, "messages.db"), { readOnly: true });
    out.indexed = db.prepare("SELECT path, text, bytes FROM memory_files WHERE bot_id = ? ORDER BY path").all(rigged.ids.asker.bot).map((row) => ({ ...row }));
    db.close();
    return out;
  });
  for (const query of [...queries, "changed", "gone", "removed"]) {
    assert.equal(node[query].result.isError, false, query);
    assert.deepEqual(rust[query], node[query], query);
  }
  assert.ok(node.pricing.result.content[0].text.includes("pricing"), "Node found the memory file");
  assert.deepEqual(rust.indexed, node.indexed);
  assert.ok(node.indexed.length >= 3);
  for (const key of ["all", "team"]) {
    assert.equal(rust[key].result.isError, true, key);
    assert.match(rust[key].result.content[0].text, /not ported/, key);
  }
});

test("a memory write cut off by kill -9 leaves a whole file and a whole journal, and both servers open it", { timeout: 300_000 }, async (t) => {
  const live = await fixture(t, 3, { names: ["one"] });
  const bot = live.ids.one;
  const base = `/api/bots/${bot}/memory`;
  const texts = Array.from({ length: 60 }, (_, index) => `# Take ${index}\n${`line ${index} `.repeat(4000)}\n`);
  const rust = live.live.rust;
  const headers = { "content-type": "application/json", ...live.ownerHeaders(rust.url) };
  let answered = 0;
  const sent = texts.map((text) => fetch(rust.url + `${base}/file`, { method: "PUT", headers, body: json({ path: "memory/kill.md", text }) })
    .then(() => { answered++; }, () => {}));
  const { waitFor } = await import("../../../../companion/test/e2e/wait.ts");
  await waitFor(() => answered >= 5, 20_000);
  rust.child.kill("SIGKILL");
  await Promise.all(sent);
  const dir = rust.dir;
  const file = await readFile(join(dir, "workspaces", bot, "memory", "kill.md"), "utf8");
  assert.ok(texts.includes(file), "the file is one whole write");
  const lines = (await readFile(join(dir, "memory-journal", `${bot}.ndjson`), "utf8")).split("\n").filter(Boolean);
  assert.ok(lines.length >= 1 && lines.length <= texts.length);
  for (const line of lines) JSON.parse(line);
  await live.cross();
  const theirs = await request(live.live.node.url, `${base}/file?path=memory/kill.md`, { headers: live.ownerHeaders(live.live.node.url) });
  assert.equal(theirs.body.text, file, "pinned Node opens what the killed Rust left");
  const again = await live.startRust(dir);
  try {
    const ours = await request(again.url, `${base}/file?path=memory/kill.md`, { headers: live.ownerHeaders(again.url) });
    assert.equal(ours.body.text, file, "Rust opens its own killed folder");
    const journal = await request(again.url, `${base}/journal?limit=200`, { headers: live.ownerHeaders(again.url) });
    assert.equal(journal.body.entries.length, lines.length);
  } finally {
    again.child.kill("SIGTERM");
    await once(again.child, "exit");
  }
});

for (const format of [2, 3]) {
  test(`workspace backup, format ${format}: the memory files and their journal are in it, as on pinned Node`, { timeout: 900_000 }, async (t) => {
    process.env.OMB_TEST_HOME ??= mkdtempSync(join(tmpdir(), "omb-backup-home-"));
    const { stageWorkspaceBackup } = await importUpstream("server/workspace-backup.ts");
    const found = await callers(t, format, { names: ["one"], config: () => ({}) });
    const bot = found.live.ids.one;
    const PASSWORD = "correct horse battery";
    for (const [path, text] of [["memory/a.md", "# A\nfirst\n"], ["memory/b.md", "# B\nsecond\n"]]) {
      await Promise.all(found.sides.map((side, i) => found.ask(side, i, "owner", "PUT", `/api/bots/${bot}/memory/file`, json({ path, text }))));
    }
    const tree = async (side, i) => {
      const made = await found.ask(side, i, "owner", "POST", "/api/workspace-backup/export", json({ password: PASSWORD, clientState: {} }));
      assert.equal(made.status, 200, JSON.stringify(made.body));
      const file = await fetch(side.url + `/api/workspace-backup/download/${made.body.id}`, { headers: found.headers("owner", i) });
      const holder = mkdtempSync(join(tmpdir(), "omb-backup-memory-"));
      t.after(() => import("../../../../server/testing/cleanup.ts").then(({ removeTempDir }) => removeTempDir(holder)));
      const archive = join(holder, "in.ombbackup");
      writeFileSync(archive, Buffer.from(await file.arrayBuffer()));
      const staged = await stageWorkspaceBackup(holder, archive, { password: PASSWORD, currentAppVersion: "9.9.9" });
      const data = join(holder, ".backups", staged.id, "staged", "data");
      return onDisk(data, bot);
    };
    const [theirs, ours] = await Promise.all(found.sides.map((side, i) => tree(side, i)));
    assert.deepEqual(ours, theirs);
    assert.ok(Object.keys(theirs).some((path) => path.endsWith("memory/a.md")) && Object.keys(theirs).some((path) => path.includes("memory-journal")), Object.keys(theirs).join());
  });
}

for (const format of [2, 3]) {
  test(`memory, format ${format}: a frozen folder refuses its writes, and deleting the bot takes its memory`, { timeout: 900_000 }, async (t) => {
    const live = await fixture(t, format, { names: ["one", "two"] });
    const [one, two] = [live.ids.one, live.ids.two];
    const ask = (side, method, path, body) => request(side.url, path, {
      method, headers: { "content-type": "application/json", ...live.ownerHeaders(side.url) }, ...(body === undefined ? {} : { body: json(body) }),
    });
    const same = (side, answer) => masked(dirless(side, answer), namer());
    const both = async (method, path, body) => {
      const [theirs, ours] = await Promise.all([live.live.node, live.live.rust].map((side) => ask(side, method, path, body)));
      assert.deepEqual(same(live.live.rust, ours), same(live.live.node, theirs), `${method} ${path}`);
      return theirs;
    };
    for (const bot of [one, two]) await both("PUT", `/api/bots/${bot}/memory/file`, { path: "memory/keep.md", text: `# ${bot}\n` });
    const before = await Promise.all([live.live.node.dir, live.live.rust.dir].map((dir) => onDisk(dir, one)));
    assert.deepEqual(before[1], before[0]);
    assert.equal((await both("POST", "/api/move/freeze", { cloud: "https://omb-t-1.fly.dev" })).status, 200);
    for (const [method, path, body] of [
      ["PUT", `/api/bots/${one}/memory/file`, { path: "memory/keep.md", text: "changed" }], ["DELETE", `/api/bots/${one}/memory/file?path=memory/keep.md`],
      ["PUT", `/api/bots/${one}/memory`, { text: "changed" }], ["POST", `/api/bots/${one}/memory/journal/x/revert`, {}],
    ]) assert.equal((await both(method, path, body)).status, 409, `${method} ${path}`);
    assert.equal((await both("GET", `/api/bots/${one}/memory/file?path=memory/keep.md`)).status, 200);
    const frozen = await Promise.all([live.live.node.dir, live.live.rust.dir].map((dir) => onDisk(dir, one)));
    assert.deepEqual(frozen[1], before[1], "a frozen server writes nothing");
    await both("DELETE", "/api/move/freeze", {});
    assert.equal((await both("DELETE", `/api/bots/${one}`)).status, 200);
    assert.equal((await both("GET", `/api/bots/${one}/memory`)).status, 404);
    assert.equal((await both("GET", `/api/bots/${two}/memory/file?path=memory/keep.md`)).status, 200);
    // Pinned Node keeps a deleted bot's journal of memory changes, diffs included; Rust removes it with the bot.
    for (const dir of [live.live.node.dir, live.live.rust.dir]) {
      const left = Object.keys(await onDisk(dir, one)).filter((path) => !path.startsWith("/memory-journal/"));
      assert.deepEqual(left, [], `the deleted bot's memory folder is gone on ${dir === live.live.node.dir ? "Node" : "Rust"}`);
      assert.ok(Object.keys(await onDisk(dir, two)).length > 0, "the other bot's memory stays");
    }
    assert.deepEqual(Object.keys(await onDisk(live.live.rust.dir, one)).filter((path) => path.includes(one) && path.includes("journal")), [], "Rust keeps no journal of a deleted bot");
    const rows = [live.live.node, live.live.rust].map((side) => {
      const db = new DatabaseSync(join(side.dir, "messages.db"), { readOnly: true });
      try { return db.prepare("SELECT bot_id, count(*) AS n FROM memory_files GROUP BY bot_id").all().map((row) => ({ ...row })); } finally { db.close(); }
    });
    assert.deepEqual(rows[1], rows[0]);
    assert.ok(!rows[0].some((row) => row.bot_id === one));
  });
}
