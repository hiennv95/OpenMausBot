import assert from "node:assert/strict";
import { once } from "node:events";
import { existsSync, mkdirSync, readFileSync, readdirSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { SERVERS, callers, view, whole } from "./cloud-send-callers.mjs";
import { fixture } from "./bot-move-rest-harness.mjs";

const FILE = "cloud-copied.json";
const stamp = (text) => (text === null ? null : text.replace(/"(first|at)":\s*\d+/g, '"$1":0'));
const kept = (dir) => (existsSync(join(dir, FILE)) ? readFileSync(join(dir, FILE), "utf8") : null);
const times = (dir) => (existsSync(join(dir, FILE)) ? JSON.parse(readFileSync(join(dir, FILE), "utf8")) : null);
const mac = { environmentId: "env-mac", label: "Amit's Mac" };

for (const format of [2, 3]) {
  test(`copied bots are kept as pinned Node keeps them, on format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const f = await fixture(t, format, { names: ["one", "two", "three"] });
    const [one, two, three] = [f.ids.one, f.ids.two, f.ids.three];
    const post = (side, body, raw = false) => fetch(`${side.url}/api/cloud-send/copied`, { method: "POST", headers: { ...f.ownerHeaders(side.url), "content-type": "application/json" }, body: raw ? body : JSON.stringify(body), signal: AbortSignal.timeout(15_000) })
      .then(async (response) => ({ status: response.status, body: await response.json().catch(() => null) }));
    const get = (side) => fetch(`${side.url}/api/cloud-send/copied`, { headers: f.ownerHeaders(side.url), signal: AbortSignal.timeout(15_000) }).then(async (response) => ({ status: response.status, body: await response.json().catch(() => null), cache: response.headers.get("cache-control") }));
    const same = (body) => stamp(JSON.stringify(body));
    const ask = async (body, label, raw = false) => {
      const [theirs, ours] = await Promise.all([f.live.node, f.live.rust].map((side) => post(side, body, raw)));
      assert.deepEqual(ours, theirs, label);
      assert.equal(stamp(kept(f.live.rust.dir)), stamp(kept(f.live.node.dir)), `file after ${label}`);
      const [read, mine] = await Promise.all([f.live.node, f.live.rust].map(get));
      assert.equal(same(mine), same(read), `read after ${label}`);
      return theirs;
    };

    await t.test("nothing copied reads as empty, and no file is made", async () => {
      const [theirs, ours] = await Promise.all([f.live.node, f.live.rust].map(get));
      assert.deepEqual(ours, theirs);
      assert.deepEqual(theirs.body, { v: 1, bots: {} });
      assert.equal(theirs.cache, "no-store");
      assert.equal(kept(f.live.rust.dir), null);
    });

    await t.test("only bots that are here are recorded, once for each place, and a repeat moves only its time", async () => {
      assert.deepEqual(await ask({ v: 1, from: mac, bots: [one, "ghost"] }, "first"), { status: 200, body: { v: 1, recorded: 1 } });
      assert.deepEqual(await ask({ v: 1, from: mac, bots: [one, two], seen: [three, "ghost"] }, "again, with a second bot"), { status: 200, body: { v: 1, recorded: 2 } });
      assert.deepEqual(await ask({ v: 1, from: { ...mac, label: "Renamed" }, bots: [], seen: [one, three] }, "seen: known only"), { status: 200, body: { v: 1, recorded: 1 } });
      assert.deepEqual(await ask({ v: 1, from: { environmentId: "env-pc", label: "" }, bots: [one] }, "a second place"), { status: 200, body: { v: 1, recorded: 1 } });
      assert.deepEqual(await ask({ v: 1, from: mac, bots: [] }, "nothing to record"), { status: 200, body: { v: 1, recorded: 0 } });
      const written = times(f.live.rust.dir);
      assert.deepEqual(Object.keys(written.bots), [one, two].sort((a, b) => Object.keys(times(f.live.node.dir).bots).indexOf(a) - Object.keys(times(f.live.node.dir).bots).indexOf(b)));
      assert.equal(written.bots[one].length, 2);
      assert.ok(written.bots[one][0].first <= written.bots[one][0].at);
    });

    await t.test("what the schema refuses is refused as Node does, and nothing is written", async () => {
      const before = kept(f.live.rust.dir);
      const good = { v: 1, from: mac, bots: [one] };
      const odd = [
        {}, [], null, "x", 1, { ...good, v: 2 }, { ...good, v: "1" }, { ...good, from: undefined }, { ...good, from: { ...mac, environmentId: "" } },
        { ...good, from: { ...mac, environmentId: "a b" } }, { ...good, from: { ...mac, environmentId: "x".repeat(201) } }, { ...good, from: { ...mac, label: "x".repeat(121) } },
        { ...good, from: { ...mac, label: 5 } }, { ...good, bots: "x" }, { ...good, bots: [1] }, { ...good, bots: [""] }, { ...good, bots: ["a b"] }, { ...good, bots: ["x".repeat(129)] },
        { ...good, bots: Array(10_001).fill("a") }, { ...good, seen: "x" }, { ...good, seen: ["a b"] }, { v: 1, from: mac },
      ];
      for (const body of odd) assert.deepEqual((await ask(body, JSON.stringify(body)?.slice(0, 60))).status, (await post(f.live.node, body)).status);
      for (const raw of ["{", "", "nul", '{"a":1}{', '{"__proto__":{}}']) await ask(raw, `raw ${raw}`, true);
      assert.equal(kept(f.live.rust.dir), before, "nothing was written by a refused body");
      assert.deepEqual(await ask({ ...good, extra: 1, from: { ...mac, more: 2 } }, "unknown keys are dropped"), { status: 200, body: { v: 1, recorded: 1 } });
      assert.notEqual(kept(f.live.rust.dir), before);
      const huge = { ...good, from: { ...mac, label: "x".repeat(600 * 1024) } };
      await ask(huge, "too large");
    });

    await t.test("a file that cannot be read is nothing copied, a link is never followed, and a write whole replaces it", async () => {
      for (const side of [f.live.node, f.live.rust]) writeFileSync(join(side.dir, FILE), "not json");
      const [theirs, ours] = await Promise.all([f.live.node, f.live.rust].map(get));
      assert.deepEqual(ours, theirs);
      assert.deepEqual(theirs.body, { v: 1, bots: {} });
      assert.deepEqual(await ask({ v: 1, from: mac, bots: [two] }, "over an unreadable file"), { status: 200, body: { v: 1, recorded: 1 } });
      assert.deepEqual(readdirSync(f.live.rust.dir).filter((name) => name.startsWith(FILE)), [FILE]);
    });

    await t.test("restart, a kill -9, and each server opening what the other wrote", async () => {
      await ask({ v: 1, from: mac, bots: [one] }, "before the restart");
      await f.reboot();
      await ask({ v: 1, from: { environmentId: "env-pc", label: "PC" }, bots: [three] }, "after the restart");
      f.live.rust.child.kill("SIGKILL");
      await once(f.live.rust.child, "exit");
      f.live.rust.lines.close();
      f.live.rust = await f.startRust(f.live.rust.dir);
      await ask({ v: 1, from: mac, bots: [three] }, "after a kill");
      await f.cross();
      await ask({ v: 1, from: { environmentId: "env-other", label: "Other" }, bots: [two] }, "each on the other's file");
    });
  });
}

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`only the owner records a copy and anyone let in reads it, as Node says, format ${format}, ${server}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: ["one"], config });
    const bot = found.live.ids.one;
    let recorded = 0;
    const agree = (ours, theirs, label, caller) => {
      const [mine, node] = [view(found.sides[1], ours), view(found.sides[0], theirs)];
      if (caller === "bot-link sign-in") assert.deepEqual([mine.status, mine.body], [node.status, node.body], label);
      else assert.deepEqual(mine, node, label);
    };
    for (const caller of found.who) {
      const body = JSON.stringify({ v: 1, from: { environmentId: `env-${caller.replace(/\W/g, "-")}`, label: caller }, bots: [bot] });
      const posted = await Promise.all(found.sides.map((side, i) => whole(side, { ...found.headers(caller, i), "content-type": "application/json" }, "POST", "/api/cloud-send/copied", body)));
      agree(posted[1], posted[0], `${caller} post`, caller);
      if (posted[0].status === 200) recorded++;
      const read = await Promise.all(found.sides.map((side, i) => whole(side, found.headers(caller, i), "GET", "/api/cloud-send/copied")));
      agree(...[read[1], read[0]].map((one) => ({ ...one, bytes: Buffer.from(stamp(one.bytes.toString())) })), `${caller} get`, caller);
      const other = await Promise.all(found.sides.map((side, i) => whole(side, found.headers(caller, i), "DELETE", "/api/cloud-send/copied")));
      agree(other[1], other[0], `${caller} delete`, caller);
    }
    assert.ok(recorded > 0, "someone may record");
  });
}
