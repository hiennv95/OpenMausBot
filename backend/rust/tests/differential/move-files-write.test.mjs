import assert from "node:assert/strict";
import { createHash, randomBytes } from "node:crypto";
import { request as httpRequest } from "node:http";
import { once } from "node:events";
import { existsSync, lstatSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { SERVERS, callers, view, whole } from "./cloud-send-callers.mjs";
import { fixture } from "./bot-move-rest-harness.mjs";

const sha = (bytes) => createHash("sha256").update(bytes).digest("hex");
const PART = 8 * 1024 * 1024;

const query = (bytes, path, extra = {}) => new URLSearchParams({ path, size: String(bytes.length), sha256: sha(bytes), offset: "0", mode: "new", ...extra });
const closedEarly = (error) => ["EPIPE", "ECONNRESET", "UND_ERR_SOCKET"].includes(error?.cause?.code ?? error?.code);
const send = (side, headers, q, bytes, again = true) => fetch(`${side.url}/api/cloud-send/files?${q}`, { method: "POST", headers: { "content-type": "application/octet-stream", ...headers }, body: bytes, signal: AbortSignal.timeout(30_000) })
  .then(async (response) => ({ status: response.status, body: await response.json().catch(() => null) }), (error) => {
    // A server that refuses a part answers and closes before the client has sent all of it; a refusal changes nothing, so it is asked once more.
    if (!again || !closedEarly(error)) throw error;
    return send(side, headers, q, bytes, false);
  });

const tree = (dir) => {
  const out = {};
  const walk = (at, rel) => {
    for (const name of readdirSync(at).sort()) {
      const full = join(at, name);
      const path = rel ? `${rel}/${name}` : name;
      let info;
      try { info = lstatSync(full); } catch (error) { if (error.code === "ENOENT") continue; throw error; }
      if (info.isDirectory()) walk(full, path);
      else out[path] = info.isSymbolicLink() ? "link" : sha(readFileSync(full));
    }
  };
  for (const top of ["workspaces", "task-workspaces", "tmp", "move-back-kept"]) if (existsSync(join(dir, top))) walk(join(dir, top), top);
  return out;
};

for (const format of [2, 3]) {
  test(`bot files come in parts like pinned Node's, on format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const f = await fixture(t, format, { names: ["one"] });
    const bot = f.ids.one;
    const ask = async (q, bytes = Buffer.alloc(0), label = "") => {
      const [theirs, ours] = await Promise.all([f.live.node, f.live.rust].map((side) => send(side, f.ownerHeaders(side.url), q, bytes)));
      assert.deepEqual(ours, theirs, `${label} ${q}`);
      assert.deepEqual(tree(f.live.rust.dir), tree(f.live.node.dir), `files after ${label} ${q}`);
      return theirs;
    };
    const base = `workspaces/${bot}`;

    await t.test("a whole file lands, and asked again changes nothing", async () => {
      const bytes = Buffer.from("hello world");
      const q = query(bytes, `${base}/notes/a.txt`);
      assert.deepEqual(await ask(q, bytes, "first"), { status: 201, body: { stored: true } });
      assert.equal(readFileSync(join(f.live.rust.dir, base, "notes/a.txt"), "utf8"), "hello world");
      assert.deepEqual(await ask(q, bytes, "again"), { status: 201, body: { stored: false } });
      assert.deepEqual(readdirSync(join(f.live.rust.dir, "tmp/move-files")), []);
      for (const side of [f.live.node, f.live.rust]) assert.equal((await fetch(`${side.url}/api/cloud-send/files`, { headers: f.ownerHeaders(side.url) }).then((r) => r.json())).files.some((file) => file.path === `${base}/notes/a.txt` && file.sha256 === sha(bytes)), true);
    });

    await t.test("a file of no bytes, and one in parts that resumes where the copy ends", async () => {
      const empty = Buffer.alloc(0);
      assert.deepEqual(await ask(query(empty, `${base}/empty`), empty, "empty"), { status: 201, body: { stored: true } });
      const bytes = randomBytes(PART + 1000);
      const first = bytes.subarray(0, PART), second = bytes.subarray(PART);
      const q = (offset) => query(bytes, `${base}/big/b.bin`, { offset: String(offset) });
      assert.deepEqual(await ask(q(5), first, "wrong start"), { status: 409, body: { received: 0 } });
      assert.deepEqual(await ask(q(0), first, "part"), { status: 200, body: { received: PART } });
      assert.deepEqual(await ask(q(0), first, "the same part again"), { status: 409, body: { received: PART } });
      assert.equal((await ask(q(PART), Buffer.concat([second, Buffer.from("x")]), "too long")).status, 413);
      assert.deepEqual(await ask(q(PART), second, "last"), { status: 201, body: { stored: true } });
      assert.equal((await ask(q(0), Buffer.concat([first, Buffer.from("x")]), "a part past the limit after landing")).status, 413);
    });

    await t.test("a part beyond 8 MiB is refused and a file that arrives different is dropped", async () => {
      const bytes = randomBytes(PART + 5);
      assert.deepEqual(await ask(query(bytes, `${base}/long`), bytes, "too big"), { status: 413, body: { error: "the part runs past the file's size", received: 0 } });
      const lying = Buffer.from("abc");
      const q = query(lying, `${base}/lie`, { sha256: "0".repeat(64) });
      assert.deepEqual(await ask(q, lying, "wrong hash"), { status: 422, body: { error: "the file arrived different from what was sent" } });
      assert.deepEqual(readdirSync(join(f.live.rust.dir, "tmp/move-files")).filter((name) => name.startsWith("0".repeat(64))), []);
    });

    await t.test("a file that is there is a conflict unless the move names the one it replaces", async () => {
      for (const side of [f.live.node, f.live.rust]) writeFileSync(join(side.dir, base, "kept.txt"), "mine");
      const bytes = Buffer.from("theirs");
      const again = (extra) => query(bytes, `${base}/kept.txt`, { offset: String(bytes.length), ...extra });
      assert.deepEqual(await ask(query(bytes, `${base}/kept.txt`), bytes, "conflict"), { status: 409, body: { conflict: true } });
      assert.equal(readFileSync(join(f.live.rust.dir, base, "kept.txt"), "utf8"), "mine");
      assert.deepEqual(await ask(again({ mode: "replace", expect: "1".repeat(64) }), Buffer.alloc(0), "wrong expect"), { status: 409, body: { conflict: true } });
      assert.deepEqual(await ask(again({ mode: "replace" }), Buffer.alloc(0), "replace without expect"), { status: 409, body: { conflict: true } });
      assert.deepEqual(await ask(again({ mode: "replace", expect: sha(Buffer.from("mine")) }), Buffer.alloc(0), "replace"), { status: 201, body: { stored: true } });
      assert.equal(readFileSync(join(f.live.rust.dir, base, "kept.txt"), "utf8"), "theirs");
      for (const side of [f.live.node, f.live.rust]) mkdirSync(join(side.dir, base, "folder"));
      assert.deepEqual(await ask(query(bytes, `${base}/folder`), bytes, "a folder there"), { status: 409, body: { conflict: true } });
    });

    await t.test("what is not a bot file, has no bot, or is not well formed answers as Node does", async () => {
      const bytes = Buffer.from("x");
      const bad = [`config.json`, `workspaces/${bot}`, `workspaces/${bot}/../x`, `workspaces/${bot}/memory/m.md`, `workspaces/${bot}/node_modules/x`, `workspaces/${bot}/skills/s/SKILL.md`, `workspaces/${bot}/.claude/x`, `task-workspaces/${bot}/t/.agents/x`, `workspaces//x`, `workspaces/${bot}/a:b`, "x".repeat(10)];
      for (const path of bad) await ask(query(bytes, path), bytes, "bad path");
      await ask(query(bytes, "workspaces/nobody/f"), bytes, "unknown bot");
      await ask(query(bytes, `task-workspaces/${bot}/thread-1/deep/f.txt`), bytes, "a conversation's folder");
      for (const odd of [{ size: "-1" }, { size: "1.5" }, { size: "" }, { size: "0x1" }, { size: "9007199254740992" }, { offset: "abc" }, { offset: "-1" }, { offset: "1e1" }, { sha256: "A".repeat(64) }, { sha256: "a" }, { mode: "other" }, { mode: "" }, { expect: "" }, { expect: "z".repeat(64) }, { path: "p".repeat(4097) }]) {
        await ask(query(bytes, `${base}/odd`, odd), bytes, JSON.stringify(odd));
      }
      for (const drop of ["path", "size", "sha256", "offset", "mode"]) { const q = query(bytes, `${base}/odd`); q.delete(drop); await ask(q, bytes, `no ${drop}`); }
      const twice = query(bytes, `${base}/twice`); twice.append("size", "99"); twice.append("size", "1");
      await ask(twice, bytes, "a name given twice");
    });

    await t.test("nothing is written through a link, and a link in the way is a conflict", async () => {
      const outside = mkdtempSync(join(tmpdir(), "omb-outside-"));
      for (const side of [f.live.node, f.live.rust]) {
        symlinkSync(outside, join(side.dir, base, "away"));
        symlinkSync(join(outside, "sink"), join(side.dir, base, "pointer"));
      }
      const bytes = Buffer.from("secret?");
      const other = Buffer.from("secret!");
      assert.deepEqual(await ask(query(bytes, `${base}/away/f`), bytes, "a folder link"), { status: 409, body: { conflict: true } });
      assert.deepEqual(await ask(query(other, `${base}/pointer`), other, "a file link"), { status: 409, body: { conflict: true } });
      assert.deepEqual(readdirSync(outside), []);
    });

    await t.test("a hang-up part way through a part keeps nothing of it", async () => {
      const bytes = randomBytes(300_000);
      const q = query(bytes, `${base}/hangup.bin`);
      for (const side of [f.live.node, f.live.rust]) {
        await new Promise((resolve) => {
          const sent = httpRequest(`${side.url}/api/cloud-send/files?${q}`, { method: "POST", headers: { ...f.ownerHeaders(side.url), "content-type": "application/octet-stream", "content-length": String(bytes.length) } });
          sent.on("error", resolve);
          sent.on("close", resolve);
          sent.write(bytes.subarray(0, 100_000), () => sent.destroy());
        });
      }
      assert.deepEqual(tree(f.live.rust.dir), tree(f.live.node.dir), "files after the hang-up");
      assert.equal(existsSync(join(f.live.rust.dir, base, "hangup.bin")), false);
      assert.deepEqual(await ask(q, bytes, "the same part sent whole"), { status: 201, body: { stored: true } });
    });

    await t.test("a restart between parts goes on from the bytes kept, and each opens what the other wrote", async () => {
      const bytes = randomBytes(PART + 10);
      const q = (offset) => query(bytes, `${base}/restart.bin`, { offset: String(offset) });
      assert.deepEqual(await ask(q(0), bytes.subarray(0, PART), "part"), { status: 200, body: { received: PART } });
      await f.reboot();
      assert.deepEqual(await ask(q(0), bytes.subarray(0, PART), "after a restart, the same part"), { status: 409, body: { received: PART } });
      f.live.rust.child.kill("SIGKILL");
      await once(f.live.rust.child, "exit");
      f.live.rust.lines.close();
      f.live.rust = await f.startRust(f.live.rust.dir);
      assert.deepEqual(await ask(q(PART), bytes.subarray(PART), "after a kill, the rest"), { status: 201, body: { stored: true } });
      assert.equal(sha(readFileSync(join(f.live.rust.dir, base, "restart.bin"))), sha(bytes));
      const second = randomBytes(PART + 10);
      const r = (offset) => query(second, `${base}/cross.bin`, { offset: String(offset) });
      assert.deepEqual(await ask(r(0), second.subarray(0, PART), "part before the crossing"), { status: 200, body: { received: PART } });
      await f.cross();
      assert.deepEqual(await ask(r(PART), second.subarray(PART), "the rest, each on the other's folder"), { status: 201, body: { stored: true } });
    });
  });
}

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`only the owner moves files in, as Node says, format ${format}, ${server}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: ["one"], config });
    const bot = found.live.ids.one;
    const bytes = Buffer.from("owner?");
    let landed = 0;
    const agree = (ours, theirs, label, caller) => {
      const [mine, node] = [view(found.sides[1], ours), view(found.sides[0], theirs)];
      if (caller === "bot-link sign-in") {
        assert.deepEqual([mine.status, mine.body], [node.status, node.body], label);
        assert.deepEqual([mine.headers["cache-control"], node.headers["cache-control"]], [null, "no-store"], "the link guard's refusal lacks no-store, as the gate test pins");
      } else assert.deepEqual(mine, node, label);
    };
    for (const caller of found.who) {
      const q = query(bytes, `workspaces/${bot}/${caller.replace(/\W/g, "-")}.txt`);
      const answers = await Promise.all(found.sides.map((side, i) => whole(side, { ...found.headers(caller, i), "content-type": "application/octet-stream" }, "POST", `/api/cloud-send/files?${q}`, bytes)));
      agree(answers[1], answers[0], caller, caller);
      if (answers[0].status === 201) landed++;
      const bad = await Promise.all(found.sides.map((side, i) => whole(side, found.headers(caller, i), "POST", "/api/cloud-send/files?path=x", bytes)));
      agree(bad[1], bad[0], `${caller} bad query`, caller);
    }
    assert.ok(landed > 0, "someone may move files in");
  });
}
