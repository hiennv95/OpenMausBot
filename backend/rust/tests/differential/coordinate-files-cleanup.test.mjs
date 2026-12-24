// What becomes of a hand-off's files: a deleted receiver takes its inbox copies and their ledger lines, batches past 30 days or the
// 2000th newest are dropped with their copies and unreferenced stored files, a stopped teammate takes back what it was told, and a
// restart in the middle leaves the copies and the ledger as they were. Pinned Node and Rust are driven the same way on data formats
// 2 and 3 and the files left on disk are compared with names, bytes and modes. Run through verification/with-upstream.mjs.
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { BRIEF, HOLD, ASK, play, quiet, request, workThread } from "./coordinate-edge-rig.mjs";
import { resultsLast, send } from "./coordinate-many-rig.mjs";
import { disk, treeOf, write } from "./coordinate-files-rig.mjs";

const DAY = 86_400_000;
const files = (names) => (seeded) => ({ [`).\n\n${ASK}`]: [send("cloud", BRIEF, { files: names })(seeded)] });
const json = (place) => ({ "content-type": "application/json", ...place.desk });

async function twice(t, format, spec) {
  const node = await play(t, "node", format, spec);
  const rust = await play(t, "rust", format, spec);
  return { node, rust, left: await disk(node.s.place), right: await disk(rust.s.place) };
}

for (const format of [2, 3]) {
  test(`a deleted receiver takes its inbox copies and their ledger lines like pinned Node on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { left, right } = await twice(t, format, {
      names: ["walk", "cloud"], rows: 2, calls: files(["report.txt", "data.csv"]),
      drive: async (s) => {
        const thread = await s.projectThread("walk");
        await write(s.place.project);
        await s.sendTo("walk", thread, ASK);
        await quiet(s, 2);
        const removed = await request(s.place.url, `/api/bots/${s.place.bot("cloud")}`, { method: "DELETE", headers: json(s.place) });
        assert.equal(removed.status, 200, JSON.stringify(removed.body));
      },
    });
    assert.equal(left.inboxes.length, 0, JSON.stringify(left.inboxes));
    assert.ok(left.ledger.batches.length === 1 && !left.ledger.batches[0].to, JSON.stringify(left.ledger));
    assert.deepEqual(right, left);
  });

  test(`batches older than 30 days or beyond the 2000 newest go with their copies like pinned Node on format ${format}`, { timeout: 300_000 }, async (t) => {
    const seed = async (s) => {
      const store = join(s.place.dir, "attachments");
      await mkdir(store, { recursive: true });
      const stored = new Map([["aged", randomUUID()], ...Array.from({ length: 2000 }, (_, index) => [index, randomUUID()])]);
      const old = (index, age) => ({
        assignmentId: `old-${index}`, way: "sent", from: { botId: "gone-bot", name: "Gone" },
        files: [{ kind: "file", path: join(store, `${stored.get(index)}.txt`), name: `old-${index}.txt`, mime: "text/plain", bytes: 4 }],
        at: Date.now() - age,
      });
      const batches = [old("aged", 31 * DAY), ...Array.from({ length: 2000 }, (_, index) => old(index, 1000 + index))];
      for (const batch of batches) await writeFile(batch.files[0].path, "old\n", { mode: 0o600 });
      await writeFile(join(s.place.dir, "handoff-files.json"), JSON.stringify({ batches, days: {} }), { mode: 0o600 });
    };
    const { left, right } = await twice(t, format, {
      names: ["walk", "cloud"], rows: 2, calls: files(["report.txt"]),
      drive: async (s) => {
        await seed(s);
        const thread = await s.projectThread("walk");
        await write(s.place.project);
        await s.sendTo("walk", thread, ASK);
      },
    });
    assert.equal(left.ledger.batches.length, 2000, "2001 old batches and the new one keep the 2000 newest");
    assert.deepEqual(right, left);
  });

  test(`a teammate stopped while it holds files takes back what it was told like pinned Node on format ${format}`, { timeout: 300_000 }, async (t) => {
    const spec = {
      names: ["walk", "cloud"], rows: 2,
      calls: (seeded) => ({ [BRIEF]: [HOLD], ...files(["report.txt", "data.csv"])(seeded) }),
      drive: async (s) => {
        const thread = await s.projectThread("walk");
        await write(s.place.project);
        await s.sendTo("walk", thread, ASK);
        await s.until(async () => Boolean(await workThread(s)) && s.rows().some((row) => row.status === "running" && row.id !== s.rows()[0].id));
        assert.equal((await s.stop("cloud", await workThread(s))).status, 200);
      },
    };
    const { node, rust, left, right } = await twice(t, format, spec);
    if (process.env.OMB_SCRATCH) await writeFile(join(process.env.OMB_SCRATCH, `files-stop-${format}.json`), JSON.stringify({ node: node.seen, rust: rust.seen }, null, 1));
    // Only the count of wakes in the asker's budget is masked: pinned Node counts none for a teammate stopped while it ran (see wakesMasked in coordinate-many-rig.mjs).
    const unwoken = (seen) => ({ ...seen.runtime, assignments: seen.runtime.assignments.map((row) => row.replace(/"wakes":\d+/u, '"wakes":"<n>"')) });
    assert.deepEqual(unwoken(rust.seen), unwoken(node.seen), "the record");
    const ordered = (seen) => Object.fromEntries(Object.entries(seen.messages).map(([thread, rows]) => [thread, resultsLast(rows)]));
    assert.deepEqual(ordered(rust.seen), ordered(node.seen), "the conversations");
    assert.ok(left.ledger.batches.length === 1, JSON.stringify(left.ledger));
    assert.deepEqual(right, left);
  });
}

test("a restart in the middle of a hand-off leaves the copies and the ledger as they were", { timeout: 300_000, skip: process.platform === "win32" }, async (t) => {
  const { scene } = await import("./coordinate-edge-rig.mjs");
  const s = await scene(t, "rust", 3, { names: ["walk", "cloud"], calls: (seeded) => ({ [BRIEF]: [HOLD], ...files(["report.txt", "data.csv"])(seeded) }) });
  const thread = await s.projectThread("walk");
  await write(s.place.project);
  await s.sendTo("walk", thread, ASK);
  await s.until(async () => Boolean(await workThread(s)) && s.rows().some((row) => row.status === "running" && row.id !== s.rows()[0].id));
  const before = { ledger: await readFile(join(s.place.dir, "handoff-files.json"), "utf8"), tree: await treeOf(join(s.place.dir, "task-workspaces")), store: await treeOf(join(s.place.dir, "attachments")) };
  assert.match(before.ledger, /"placed"/u);
  await s.place.stopRust();
  await s.place.startRust();
  assert.equal(await readFile(join(s.place.dir, "handoff-files.json"), "utf8"), before.ledger, "the ledger is as it was");
  assert.deepEqual(await treeOf(join(s.place.dir, "task-workspaces")), before.tree, "the copies are as they were");
  assert.deepEqual(await treeOf(join(s.place.dir, "attachments")), before.store, "the stored files are as they were");
  await s.place.releaseCalls();
});
