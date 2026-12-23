import assert from "node:assert/strict";
import { once } from "node:events";
import { createHash, randomBytes } from "node:crypto";
import { existsSync, lstatSync, mkdirSync, readFileSync, readdirSync, symlinkSync, writeFileSync } from "node:fs";
import { request as httpRequest } from "node:http";
import { join } from "node:path";
import { test } from "node:test";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";
import { SERVERS, callers, view, whole } from "./cloud-send-callers.mjs";
import { fixture } from "./bot-move-rest-harness.mjs";

const NAME = (stem) => `${stem}.png`;
const PATH = (name) => `/api/cloud-send/chats/attachment/${name}`;
const sha = (bytes) => createHash("sha256").update(bytes).digest("hex");
const MAX = 100 * 1024 * 1024;

const folder = (side) => {
  const dir = join(side.dir, "attachments");
  return existsSync(dir) ? Object.fromEntries(readdirSync(dir).sort().map((name) => [name, lstatSync(join(dir, name)).isFile() ? `${sha(readFileSync(join(dir, name)))}:${(lstatSync(join(dir, name)).mode & 0o777).toString(8)}` : "other"])) : {};
};

for (const format of [2, 3]) {
  test(`an attachment is kept under its name as Node keeps it, on format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const f = await fixture(t, format, { names: ["one"] });
    const sides = () => [f.live.node, f.live.rust];
    const post = (side, name, bytes, extra = {}) => fetch(side.url + PATH(name), { method: "POST", headers: { ...f.ownerHeaders(side.url), "content-type": "application/octet-stream", ...extra }, body: bytes, signal: AbortSignal.timeout(30_000) })
      .then(async (response) => ({ status: response.status, body: await response.json().catch(() => null), cache: response.headers.get("cache-control") }));
    const ask = async (name, bytes, label, method = "POST") => {
      const [theirs, ours] = await Promise.all(sides().map((side) => method === "POST" ? post(side, name, bytes) : fetch(side.url + PATH(name), { method, headers: f.ownerHeaders(side.url) }).then(async (r) => ({ status: r.status, body: await r.json().catch(() => null), cache: r.headers.get("cache-control") }))));
      assert.deepEqual(ours, theirs, label);
      assert.deepEqual(folder(f.live.rust), folder(f.live.node), `files after ${label}`);
      return theirs;
    };

    await t.test("a file is stored once, whole, private, and the same name again changes nothing", async () => {
      const bytes = randomBytes(5 * 1024 * 1024);
      assert.deepEqual(await ask(NAME("one"), bytes, "first"), { status: 201, body: { stored: true }, cache: "no-store" });
      assert.deepEqual(Object.values(folder(f.live.rust)), [`${sha(bytes)}:600`]);
      assert.deepEqual(await ask(NAME("one"), bytes, "again"), { status: 200, body: { stored: false }, cache: "no-store" });
      assert.deepEqual(await ask(NAME("one"), randomBytes(10), "different bytes, same name"), { status: 200, body: { stored: false }, cache: "no-store" });
      assert.deepEqual(await ask(NAME("empty"), Buffer.alloc(0), "no bytes"), { status: 201, body: { stored: true }, cache: "no-store" });
      for (const side of sides()) {
        const got = await fetch(side.url + PATH(NAME("one")), { headers: f.ownerHeaders(side.url) });
        assert.equal(sha(Buffer.from(await got.arrayBuffer())), sha(bytes), "read back");
      }
    });

    await t.test("a body without a length is kept the same", async () => {
      const bytes = randomBytes(300_000);
      const answers = await Promise.all(sides().map((side) => new Promise((resolve, reject) => {
        const sent = httpRequest(side.url + PATH(NAME("chunked")), { method: "POST", headers: { ...f.ownerHeaders(side.url), "content-type": "application/octet-stream", "transfer-encoding": "chunked" } }, (response) => {
          const parts = [];
          response.on("data", (part) => parts.push(part));
          response.on("end", () => resolve({ status: response.statusCode, body: JSON.parse(Buffer.concat(parts).toString()) }));
        });
        sent.on("error", reject);
        sent.write(bytes.subarray(0, 100_000));
        sent.end(bytes.subarray(100_000));
      })));
      assert.deepEqual(answers[1], answers[0]);
      assert.deepEqual(answers[0], { status: 201, body: { stored: true } });
      assert.deepEqual(folder(f.live.rust), folder(f.live.node));
    });

    await t.test("a name that is not an attachment's is no attachment, whatever the method", async () => {
      for (const name of ["x", "a.b.c", "a b.png", ".png", "a.", `${"a".repeat(81)}.png`, "a.abcdefghijk", "..", "%2e%2e", "a%2Fb.png", "a%5Cb.png", "é.png"]) {
        for (const method of ["POST", "GET", "PUT", "DELETE"]) await ask(name, Buffer.from("x"), `${method} ${name}`, method);
      }
      assert.deepEqual((await ask(NAME("one"), undefined, "put", "PUT")).status, 405);
    });

    await t.test("a folder or a link in the way is a conflict, and nothing is written through it", async () => {
      const outside = join(f.live.rust.dir, "..", `outside-${process.pid}`);
      mkdirSync(outside, { recursive: true });
      for (const side of sides()) {
        mkdirSync(join(side.dir, "attachments", "dir.png"));
        symlinkSync(join(outside, "sink"), join(side.dir, "attachments", "link.png"));
        writeFileSync(join(outside, "real"), "kept");
        symlinkSync(join(outside, "real"), join(side.dir, "attachments", "tolink.png"));
      }
      for (const name of ["dir.png", "link.png", "tolink.png"]) assert.equal((await ask(name, Buffer.from("new"), name)).status, 409);
      assert.equal(existsSync(join(outside, "sink")), false);
      assert.equal(readFileSync(join(outside, "real"), "utf8"), "kept");
    });

    await t.test("a length past the limit is refused before the body is read", async () => {
      const answers = await Promise.all(sides().map((side) => new Promise((resolve, reject) => {
        const sent = httpRequest(side.url + PATH(NAME("big")), { method: "POST", headers: { ...f.ownerHeaders(side.url), "content-type": "application/octet-stream", "content-length": String(MAX + 1) } }, (response) => {
          const parts = [];
          response.on("data", (part) => parts.push(part));
          response.on("end", () => { sent.destroy(); resolve({ status: response.statusCode, body: JSON.parse(Buffer.concat(parts).toString()) }); });
        });
        sent.on("error", (error) => (error.code === "ECONNRESET" || error.code === "EPIPE" ? undefined : reject(error)));
        sent.flushHeaders();
      })));
      assert.deepEqual(answers[1], answers[0]);
      assert.equal(answers[0].status, 413);
      assert.deepEqual(folder(f.live.rust), folder(f.live.node));
    });

    await t.test("a hang-up part way leaves nothing of the file", async () => {
      const bytes = randomBytes(300_000);
      const partial = (dir) => readdirSync(join(dir, "attachments")).some((name) => name.endsWith(".partial"));
      for (const side of sides()) {
        const sent = httpRequest(side.url + PATH(NAME("hangup")), { method: "POST", headers: { ...f.ownerHeaders(side.url), "content-type": "application/octet-stream", "content-length": String(bytes.length) } });
        const closed = new Promise((resolve) => { sent.on("error", resolve); sent.on("close", resolve); });
        sent.write(bytes.subarray(0, 100_000));
        await waitFor(() => partial(side.dir), 10_000);
        sent.destroy();
        await closed;
      }
      await waitFor(() => sides().every((side) => !partial(side.dir)), 10_000);
      assert.deepEqual(folder(f.live.rust), folder(f.live.node));
      assert.equal(existsSync(join(f.live.rust.dir, "attachments", NAME("hangup"))), false);
      assert.deepEqual(await ask(NAME("hangup"), bytes, "sent whole after"), { status: 201, body: { stored: true }, cache: "no-store" });
    });

    await t.test("a restart, a kill -9, and each server opening what the other kept", async () => {
      const bytes = randomBytes(1000);
      await ask(NAME("before"), bytes, "before the restart");
      await f.reboot();
      assert.deepEqual(await ask(NAME("before"), bytes, "after a restart"), { status: 200, body: { stored: false }, cache: "no-store" });
      f.live.rust.child.kill("SIGKILL");
      await once(f.live.rust.child, "exit");
      f.live.rust.lines.close();
      f.live.rust = await f.startRust(f.live.rust.dir);
      assert.deepEqual(await ask(NAME("before"), bytes, "after a kill"), { status: 200, body: { stored: false }, cache: "no-store" });
      await ask(NAME("after"), bytes, "after a kill, a new one");
      await f.cross();
      assert.deepEqual(await ask(NAME("before"), bytes, "on the other's folder"), { status: 200, body: { stored: false }, cache: "no-store" });
      assert.deepEqual(await ask(NAME("crossed"), bytes, "a new one on the other's folder"), { status: 201, body: { stored: true }, cache: "no-store" });
    });
  });
}

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`every caller is answered as Node answers it, format ${format}, ${server}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: ["one"], config });
    let stored = 0;
    for (const caller of found.who) {
      const name = NAME(`c-${caller.replace(/\W/g, "-")}`);
      const answers = await Promise.all(found.sides.map((side, i) => whole(side, { ...found.headers(caller, i), "content-type": "application/octet-stream" }, "POST", PATH(name), Buffer.from(caller))));
      const [mine, node] = [view(found.sides[1], answers[1]), view(found.sides[0], answers[0])];
      if (caller === "bot-link sign-in") assert.deepEqual([mine.status, mine.body], [node.status, node.body], caller);
      else assert.deepEqual(mine, node, caller);
      if (answers[0].status === 201) stored++;
    }
    assert.ok(stored > 0, "someone may keep an attachment");
    assert.deepEqual(folder(found.sides[1]), folder(found.sides[0]));
  });
}
