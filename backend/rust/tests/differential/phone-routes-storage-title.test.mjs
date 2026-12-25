import assert from "node:assert/strict";
import { mkdir, readdir, utimes, writeFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { http } from "../../../../companion/test/e2e/rig.ts";
import { call, JSON_HEADERS, rig, TOPOLOGIES } from "./companion-rig.mjs";

const skip = process.platform === "win32";
const OLD = "0b6f8a1e-2c3d-4e5f-8a9b-0c1d2e3f4a5b.png";
const YOUNG = "1c7a9b2f-3d4e-4f60-9b0c-1d2e3f4a5b6c.png";
const PARTIAL = ".openmaus-upload-0a-1b.partial";
const KEPT = "2d8b0c3a-4e5f-4071-8c1d-2e3f4a5b6c7d.md";

const parsed = (answer) => {
  const text = answer.body.toString();
  try { return { status: answer.status, body: text ? JSON.parse(text) : null }; } catch { return { status: answer.status, body: text }; }
};

async function seed(dir) {
  const attachments = join(dir, "attachments");
  await mkdir(attachments, { recursive: true, mode: 0o700 });
  const hourAgo = new Date(Date.now() - 60 * 60 * 1000);
  await writeFile(join(attachments, OLD), Buffer.alloc(40));
  await utimes(join(attachments, OLD), hourAgo, hourAgo);
  await writeFile(join(attachments, YOUNG), Buffer.alloc(20));
  await writeFile(join(attachments, PARTIAL), Buffer.alloc(5));
  await mkdir(join(dir, "attachment-originals"), { recursive: true });
  await writeFile(join(dir, "attachment-originals", KEPT), Buffer.alloc(3));
}

test("a phone reads attachment storage as pinned Node serves it; a clear is answered without removing a file Node keeps", {
  skip, timeout: 240_000,
}, async (t) => {
  const results = {};
  for (const topology of TOPOLOGIES) {
    const r = await rig(t, topology, { reply: "Unused reply.", cadence: "8:100" });
    const dir = join(dirname(r.companionDir), "workspace");
    await seed(dir);
    const [phone] = r.devices;
    const session = await r.connect(phone.token);
    const read = parsed(await http(session, "GET", "/api/attachment-storage", { token: phone.token }));
    const desktopRead = await call(r.api, "GET", "/api/attachment-storage");
    const put = parsed(await http(session, "PUT", "/api/attachment-storage", { token: phone.token, headers: JSON_HEADERS, body: "{}" }));
    const clear = parsed(await http(session, "POST", "/api/attachment-storage", { token: phone.token, headers: JSON_HEADERS, body: "{}" }));
    const left = (await readdir(join(dir, "attachments"))).sort();
    session.shutdown();
    results[topology] = { read, desktopRead, put: put.status, clear, left };
    t.diagnostic(JSON.stringify({ topology, ...results[topology] }));
  }
  assert.equal(results.T1.read.status, 200);
  assert.deepEqual(results.T1.read.body, results.T1.desktopRead.body);
  for (const topology of ["T2", "T3"]) {
    assert.deepEqual(results[topology].read, results.T1.read, `${topology} read`);
    assert.deepEqual(results[topology].desktopRead, results.T1.desktopRead, `${topology} desktop read`);
    assert.equal(results[topology].put, results.T1.put, `${topology} other method`);
    // Gap (B4): Node clears old unkept files; Rust answers 501 and removes nothing.
    assert.equal(results[topology].clear.status, 501, `${topology} clear`);
    assert.deepEqual(results[topology].left, [PARTIAL, OLD, YOUNG].sort(), `${topology} files after clear`);
  }
  assert.equal(results.T1.clear.status, 200);
  assert.ok(!results.T1.left.includes(OLD) && results.T1.left.includes(YOUNG) && results.T1.left.includes(PARTIAL));
});

test("a phone asking for a new task title is refused or answered as pinned Node until the model step", {
  skip, timeout: 240_000,
}, async (t) => {
  const results = {};
  for (const topology of TOPOLOGIES) {
    const r = await rig(t, topology, { reply: "Unused reply.", cadence: "8:100" });
    const [phone] = r.devices;
    const session = await r.connect(phone.token);
    const before = await call(r.api, "GET", "/api/bots");
    const title = (body) => body.bots.find((bot) => bot.id === r.bot)?.tasks?.find((task) => task.threadId === r.thread)?.title;
    const missingTask = parsed(await http(session, "POST", `/api/bots/${r.bot}/tasks/no-such-thread/title`, { token: phone.token, headers: JSON_HEADERS, body: "{}" }));
    const missingBot = parsed(await http(session, "POST", `/api/bots/no-such-bot/tasks/${r.thread}/title`, { token: phone.token, headers: JSON_HEADERS, body: "{}" }));
    const known = parsed(await http(session, "POST", `/api/bots/${r.bot}/tasks/${r.thread}/title`, { token: phone.token, headers: JSON_HEADERS, body: "{}" }));
    const desktopMissing = await call(r.api, "POST", `/api/bots/${r.bot}/tasks/no-such-thread/title`, {});
    const after = await call(r.api, "GET", "/api/bots");
    session.shutdown();
    results[topology] = { missingTask, missingBot, known, desktopMissing, before: title(before.body), after: title(after.body) };
    t.diagnostic(JSON.stringify({ topology, ...results[topology] }));
  }
  assert.deepEqual(results.T1.missingTask, { status: 404, body: { error: "no such task" } });
  for (const topology of ["T2", "T3"]) {
    for (const name of ["missingTask", "missingBot", "desktopMissing"]) {
      assert.deepEqual(results[topology][name], results.T1[name], `${topology} ${name}`);
    }
    // Gap (B4): the gate, the in-progress and empty-excerpt checks and the model one-shot are not ported; Rust answers 501.
    assert.equal(results[topology].known.status, 501, `${topology} known task`);
    assert.equal(results[topology].after, results[topology].before, `${topology} title unchanged`);
  }
});
