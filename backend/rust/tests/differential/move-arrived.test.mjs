import assert from "node:assert/strict";
import { once } from "node:events";
import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { SERVERS, callers, fetchBoth, view } from "./cloud-send-callers.mjs";

const ARRIVED = "/api/cloud-send/arrived";
const HOME = "/api/cloud-send/home";
const FILE = "moved-from.json";
const owner = "admin phone";
const hook = (id, bot, name) => ({
  id, endpointId: `end-${id}`, name, prompt: "p", botId: bot, runOn: "maus", enabled: true, createdAt: 1, updatedAt: 1, deliveryCount: 0, secretHash: "a".repeat(64),
});

const kept = (side) => (existsSync(join(side.dir, FILE)) ? readFileSync(join(side.dir, FILE), "utf8") : null);
const timeless = (text) => (text === null ? null : text.replace(/"at":-?\d+/u, '"at":0'));
const strays = (side) => readdirSync(side.dir).filter((name) => name.startsWith(`${FILE}.`));

/** Both servers asked alike, the answers and the file each leaves compared. */
function asking(found) {
  return async (caller, method, path, body, label = "") => {
    const raw = body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body);
    const [theirs, ours] = await fetchBoth(found, caller, method, path, raw);
    const [want, got] = [view(found.sides[0], theirs), view(found.sides[1], ours)];
    const what = `${caller} ${method} ${path} ${raw?.slice(0, 120) ?? ""} ${label}`;
    assert.deepEqual(got, want, what);
    assert.equal(timeless(kept(found.sides[1])), timeless(kept(found.sides[0])), `file after ${what}`);
    assert.deepEqual(strays(found.sides[1]), strays(found.sides[0]), `no staging file left after ${what}`);
    return want;
  };
}

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`what a move keeps of where its bots came from, format ${format}, ${server}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: ["one"], config });
    const ask = asking(found);

    await t.test("every kind of caller, every method, on both routes", async () => {
      for (const caller of found.who) {
        for (const path of [ARRIVED, HOME]) {
          for (const body of [{ v: 1, computer: "Mac", webhooks: [] }, { v: 1 }, {}, undefined]) await ask(caller, "POST", path, body, "matrix");
          for (const method of ["GET", "PUT", "PATCH", "DELETE"]) await ask(caller, method, path, method === "GET" ? undefined : "{}", "other method");
          await ask(caller, "POST", HOME, { v: 1 }, "clear");
        }
      }
    });

    if (server !== "one owner") return;

    await t.test("an arrival is kept once, with its first time, and a later one changes only the name", async () => {
      assert.equal(kept(found.sides[1]), null);
      await ask(owner, "POST", ARRIVED, { v: 1, computer: "  Mac mini  ", webhooks: [], place: " My server " }, "first");
      const first = kept(found.sides[1]);
      assert.match(first, /^\{"computer":"Mac mini","at":\d+,"told":\[\]\}$/u);
      const at = JSON.parse(first).at;
      assert.ok(Math.abs(at - Date.now()) < 60_000);
      await ask(owner, "POST", ARRIVED, { v: 1, computer: "Laptop", webhooks: ["no-such-hook", "no-such-hook"] }, "second");
      assert.equal(JSON.parse(kept(found.sides[1])).at, at);
      assert.equal(JSON.parse(kept(found.sides[0])).computer, "Laptop");
      await ask(owner, "POST", ARRIVED, { v: 1, computer: "Laptop", webhooks: [] }, "a repeat adds nothing");
      await ask(owner, "POST", HOME, { v: 1 }, "home");
      assert.equal(kept(found.sides[1]), null);
      await ask(owner, "POST", HOME, { v: 1 }, "home again, nothing kept");
    });

    await t.test("a body is taken or refused as the schema says, and a refusal writes nothing", async () => {
      const ok = { v: 1, computer: "Mac", webhooks: [] };
      const long = (units) => "ü".repeat(units);
      const bodies = [
        ok, { ...ok, extra: 1 }, { ...ok, place: "Server" }, { ...ok, place: "" }, { ...ok, place: "   " }, { ...ok, place: long(120) }, { ...ok, place: long(121) }, { ...ok, place: 5 }, { ...ok, place: null },
        { ...ok, computer: "" }, { ...ok, computer: "   " }, { ...ok, computer: "\u00a0\ufeff" }, { ...ok, computer: long(120) }, { ...ok, computer: ` ${long(120)} ` }, { ...ok, computer: long(121) },
        { ...ok, computer: "\u{1F600}".repeat(120) }, { ...ok, computer: "\u{1F600}".repeat(121) }, { ...ok, computer: 1 }, { ...ok, computer: null }, { v: 1, webhooks: [] },
        { v: 1, computer: "Mac" }, { ...ok, webhooks: "x" }, { ...ok, webhooks: [1] }, { ...ok, webhooks: [""] }, { ...ok, webhooks: ["a b"] }, { ...ok, webhooks: ["x".repeat(129)] },
        { ...ok, webhooks: Array.from({ length: 500 }, (_, index) => `h${index}`) }, { ...ok, webhooks: Array.from({ length: 501 }, (_, index) => `h${index}`) },
        { ...ok, v: 2 }, { ...ok, v: "1" }, { computer: "Mac", webhooks: [] }, [], null, "x", 1,
      ];
      for (const body of bodies) {
        await ask(owner, "POST", ARRIVED, body, "schema");
        await ask(owner, "POST", HOME, { v: 1 }, "reset");
      }
      for (const body of ["", "not json", "{", JSON.stringify({ ...ok, pad: "x".repeat(70_000) }), JSON.stringify({ ...ok, pad: "x".repeat(60_000) })]) {
        await ask(owner, "POST", ARRIVED, body, "raw");
        await ask(owner, "POST", HOME, { v: 1 }, "reset");
      }
      const homes = [{ v: 1 }, { v: 1, webhooks: [] }, { v: 1, webhooks: ["a"] }, { v: 1, webhooks: [1] }, { v: 1, webhooks: ["a b"] }, { v: 1, webhooks: Array.from({ length: 501 }, () => "a") }, { v: 2 }, {}, [], null, "x"];
      for (const body of homes) await ask(owner, "POST", HOME, body, "home schema");
      for (const body of ["", "not json", JSON.stringify({ v: 1, pad: "x".repeat(70_000) })]) await ask(owner, "POST", HOME, body, "home raw");
    });

    await t.test("what a file says is read as Node reads it", async () => {
      const lay = (text) => { for (const side of found.sides) writeFileSync(join(side.dir, FILE), text); };
      const records = [
        `{"computer":"Old","at":5,"told":["a","b","a",1,null,"c"]}`, `{"computer":"Old","at":5}`, `{"computer":"Old","at":5,"told":"x"}`, `{"computer":"  ","at":5,"told":["a"]}`,
        `{"computer":"Old","at":5.5,"told":["a"]}`, `{"computer":"Old","at":9007199254740993,"told":["a"]}`, `{"computer":"Old","at":-7,"told":["a"]}`, `{"computer":"Old","at":"5"}`, `{"computer":"Old","at":1e3,"told":["z"]}`,
        `{"computer":5,"at":5}`, `[]`, `null`, `"text"`, `not json`, ``, `{"computer":"Old","at":5,"told":["a"],"more":1}`,
      ];
      for (const text of records) {
        lay(text);
        await ask(owner, "POST", ARRIVED, { v: 1, computer: "New", webhooks: ["b"] }, `over ${text.slice(0, 40)}`);
        lay(text);
        await ask(owner, "POST", HOME, { v: 1, webhooks: ["a"] }, `home over ${text.slice(0, 40)}`);
        assert.equal(kept(found.sides[1]), null, "home takes the record away");
      }
    });

    await t.test("each opens the file the other wrote, and a repeat adds nothing", async () => {
      await ask(owner, "POST", HOME, { v: 1 }, "start clean");
      await ask(owner, "POST", ARRIVED, { v: 1, computer: "Mac", webhooks: [] }, "both write");
      const rust = readFileSync(join(found.sides[1].dir, FILE));
      const node = readFileSync(join(found.sides[0].dir, FILE));
      assert.equal(timeless(rust.toString()), timeless(node.toString()));
      writeFileSync(join(found.sides[0].dir, FILE), rust);
      writeFileSync(join(found.sides[1].dir, FILE), node);
      await ask(owner, "POST", ARRIVED, { v: 1, computer: "Again", webhooks: ["x"] }, "each over the other's");
      const at = JSON.parse(kept(found.sides[1])).at;
      assert.equal(JSON.parse(kept(found.sides[0])).at, JSON.parse(rust.toString()).at, "Node kept the time Rust's file named");
      assert.equal(at, JSON.parse(node.toString()).at, "Rust kept the time Node's file named");
      await ask(owner, "POST", ARRIVED, { v: 1, computer: "Again", webhooks: ["x"] }, "repeat");
      assert.equal(JSON.parse(kept(found.sides[1])).at, at);
      await ask(owner, "POST", HOME, { v: 1, webhooks: ["x"] }, "home names one");
    });

    await t.test("a link or a folder in the file's place is refused whole by Rust, which writes and removes nothing", async () => {
      const dir = found.sides[1].dir;
      for (const make of [(path) => mkdirSync(path), (path) => symlinkSync(join(dir, "elsewhere.json"), path)]) {
        rmSync(join(dir, FILE), { recursive: true, force: true });
        make(join(dir, FILE));
        for (const [path, body] of [[ARRIVED, { v: 1, computer: "Mac", webhooks: [] }], [HOME, { v: 1 }]]) {
          const [, ours] = await fetchBoth(found, owner, "POST", path, JSON.stringify(body));
          assert.equal(ours.status, 501, path);
          assert.ok(readdirSync(dir).includes(FILE), "left as it was");
          assert.deepEqual(strays(found.sides[1]), []);
        }
        rmSync(join(dir, FILE), { recursive: true, force: true });
      }
    });
  });
}

for (const format of [2, 3]) {
  test(`a webhook a bot would be told about is refused whole, and nothing else, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, {
      names: ["one"],
      files: (ids) => ({ "webhooks.json": { version: 1, deliveries: [], webhooks: [hook("hook-one", ids.one, "Orders"), hook("hook-ghost", "no-such-bot", "Gone")] } }),
    });
    const ask = asking(found);
    const rust = found.sides[1];
    const after = async (path, body) => {
      const [theirs, ours] = await fetchBoth(found, owner, "POST", path, JSON.stringify(body));
      return { node: theirs.status, rust: ours.status, body: JSON.parse(ours.bytes.toString()) };
    };
    await t.test("a webhook that is not named is arrived as Node does", async () => {
      await ask(owner, "POST", ARRIVED, { v: 1, computer: "Mac", webhooks: ["hook-unknown"] }, "named, not a hook");
      await ask(owner, "POST", HOME, { v: 1 }, "clear");
    });
    await t.test("a webhook that exists is told by Node and refused by Rust, which keeps nothing", async () => {
      for (const webhooks of [["hook-one"], ["hook-ghost"], ["hook-one", "hook-ghost"]]) {
        const answers = await after(ARRIVED, { v: 1, computer: "Mac", webhooks });
        assert.deepEqual([answers.node, answers.rust], [200, 501], webhooks.join());
        assert.match(answers.body.error, /not available on this server yet/u);
        assert.equal(kept(rust), null);
        rmSync(join(found.sides[0].dir, FILE), { force: true });
      }
    });
    await t.test("a record that names a webhook is kept by a refused home", async () => {
      for (const side of found.sides) writeFileSync(join(side.dir, FILE), `{"computer":"Mac","at":5,"told":["hook-one","other"]}`);
      const answers = await after(HOME, { v: 1 });
      assert.deepEqual([answers.node, answers.rust], [200, 501]);
      assert.equal(kept(rust), `{"computer":"Mac","at":5,"told":["hook-one","other"]}`);
      const only = await after(HOME, { v: 1, webhooks: ["other"] });
      assert.deepEqual([only.node, only.rust], [200, 200], "a record whose named webhooks are not told is taken away");
      assert.equal(kept(rust), null);
    });
  });
}

for (const format of [2, 3]) {
  test(`a kill -9 leaves the record whole or not changed, and the next request finishes, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: ["one"] });
    const f = found.live;
    const rust = found.sides[1];
    const names = Array.from({ length: 200 }, (_, index) => `Computer ${index} ${"x".repeat(100)}`);
    const post = (name) => found.ask(rust, 1, owner, "POST", ARRIVED, JSON.stringify({ v: 1, computer: name, webhooks: [] })).catch(() => null);
    const first = JSON.stringify({ v: 1, computer: "Before", webhooks: [] });
    assert.equal((await found.ask(rust, 1, owner, "POST", ARRIVED, first)).status, 200);
    const sending = Promise.all(names.map(post));
    const deadline = Date.now() + 30_000;
    while (!(kept(rust) ?? "").includes("Computer")) {
      assert.ok(Date.now() < deadline, "no record changed");
      await new Promise((resolve) => setImmediate(resolve));
    }
    f.live.rust.child.kill("SIGKILL");
    await once(f.live.rust.child, "exit");
    await sending;
    const text = kept(rust);
    assert.ok(text !== null, "the record is there");
    assert.match(JSON.parse(text).computer, /^(Before|Computer \d+ x+)$/u, "the record is whole");
    f.live.rust.lines.close();
    f.live.rust = await f.startRust(rust.dir);
    found.sides[1] = f.live.rust;
    const again = await found.ask(f.live.rust, 1, owner, "POST", ARRIVED, JSON.stringify({ v: 1, computer: "After", webhooks: [] }));
    assert.ok([200, 401].includes(again.status), `after a restart: ${again.status}`);
    if (again.status === 200) assert.equal(JSON.parse(kept(f.live.rust)).computer, "After");
  });
}
