import assert from "node:assert/strict";
import { mkdir, writeFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { callers, fetchBoth, view, whole } from "./cloud-send-callers.mjs";

const SCOPE = "/api/cloud-send/scope";
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const arrange = `
  for (const name of ["one", "two", "three", "four"]) store.appendMessage(store.bot(bots[name]).threadId, { role: "user", kind: "text", text: "hello " + name });
  store.createTask(bots.one, "side");
  store.createGroup("one and two", [bots.one, bots.two]);
  store.createGroup("one and three", [bots.one, bots.three]);
  store.createGroup("two and four", [bots.two, bots.four]);
  store.createGroup("only the starter", [starter]);
  store.createGroup("starter and one", [starter, bots.one]);
  const talk = store.createGroup("Talk", [bots.four, bots.two]);
  store.appendMessage(talk.threadId, { role: "user", kind: "text", text: "in talk" });
  store.createGroup("Direct one four", [bots.one, bots.four], true);
`;
const NAMES = ["one", "two", "three", "four"];
const start = (t, format, config) => callers(t, format, { names: NAMES, arrange, config });

/** Masked: the token a scope is, and the disk's free bytes, which move between two reads. */
function masked(side, answer) {
  const seen = view(side, answer);
  if (seen.body?.space) seen.body.space = "disk";
  return seen;
}

async function scopeOf(found, caller, bots) {
  const tokens = [];
  for (const [index, side] of found.sides.entries()) {
    const made = await found.ask(side, index, caller, "POST", SCOPE, JSON.stringify({ v: 1, bots }));
    assert.equal(made.status, 200, JSON.stringify(made));
    assert.match(made.body.scope, UUID);
    tokens.push(made.body.scope);
  }
  return tokens;
}

/** The same request on each side, with each side's own token where the path says `TOKEN`. */
async function withScope(found, caller, method, path, tokens, body) {
  const [theirs, ours] = await Promise.all(found.sides.map((side, index) => whole(side, found.headers(caller, index), method, path.replaceAll("TOKEN", tokens[index]), body)));
  assert.deepEqual(masked(found.sides[1], ours), masked(found.sides[0], theirs), `${caller} ${method} ${path} ${body ?? ""}`);
  return masked(found.sides[0], theirs);
}

async function put(side, path, content) {
  await mkdir(dirname(join(side.dir, path)), { recursive: true });
  await writeFile(join(side.dir, path), content);
}

for (const format of [2, 3]) {
  test(`a move names its bots once and Rust answers as Node does, format ${format}`, { timeout: 900_000 }, async (t) => {
    const found = await start(t, format, () => ({}));
    const { starter, ...ids } = { starter: found.live.seeded.starter, ...found.live.ids };
    const everyone = [starter, ...Object.values(ids)];

    await t.test("every kind of caller asks the same and is answered the same", async () => {
      let made = 0;
      for (const caller of found.who) {
        for (const body of [JSON.stringify({ v: 1, bots: [ids.one] }), "{}"]) {
          const [theirs, ours] = await fetchBoth(found, caller, "POST", SCOPE, body);
          const [want, got] = [view(found.sides[0], theirs), view(found.sides[1], ours)];
          if (want.status === 200) {
            assert.match(want.body.scope, UUID);
            assert.match(got.body.scope, UUID);
            want.body.scope = got.body.scope = "<uuid>";
            made++;
          }
          assert.deepEqual(got, want, `${caller} ${body}`);
        }
        for (const method of ["GET", "PUT", "PATCH", "DELETE"]) {
          const [theirs, ours] = await fetchBoth(found, caller, method, SCOPE, method === "GET" ? undefined : "{}");
          assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), `${caller} ${method}`);
        }
      }
      assert.ok(made >= 5, `${made} scopes made`);
    });

    await t.test("a body is taken or refused as the schema says, with a cap on its size", async () => {
      const ids100k = Array.from({ length: 100_000 }, (_, index) => `b${index}`);
      const bodies = [
        { v: 1, bots: [ids.one] }, { v: 1, bots: [ids.one], extra: true }, { v: 1.0, bots: ["a"] }, { v: 2, bots: ["a"] }, { v: "1", bots: ["a"] }, { bots: ["a"] },
        { v: 1, bots: [] }, { v: 1 }, { v: 1, bots: "a" }, { v: 1, bots: [1] }, { v: 1, bots: [null] }, { v: 1, bots: [""] }, { v: 1, bots: ["a b"] }, { v: 1, bots: ["a/b"] },
        { v: 1, bots: ["é"] }, { v: 1, bots: ["x".repeat(128)] }, { v: 1, bots: ["x".repeat(129)] }, { v: 1, bots: ["a", "a", "a"] }, { v: 1, bots: ids100k },
        { v: 1, bots: [...ids100k, "one-more"] }, [], null, "text", 1, true,
      ];
      const raw = ["", "not json", "{", '{"v":1,"bots":["a"]}  ', '\ufeff{"v":1,"bots":["a"]}', '{"v":1,"bots":["a"],"v":2}', '{"v":1,"bots":["a"]}{"v":1}', "[", "nul"];
      for (const body of [...bodies.map((one) => JSON.stringify(one)), ...raw]) {
        const [theirs, ours] = await fetchBoth(found, "owner", "POST", SCOPE, body);
        const [want, got] = [view(found.sides[0], theirs), view(found.sides[1], ours)];
        if (want.body?.scope) { assert.match(got.body?.scope ?? "", UUID); want.body.scope = got.body.scope = "<uuid>"; }
        assert.deepEqual(got, want, body.length > 200 ? `${body.slice(0, 60)}… (${body.length} bytes)` : body);
      }
      const under = JSON.stringify({ v: 1, bots: ["a"], pad: "x".repeat(8 * 1024 * 1024 - 100) });
      const over = JSON.stringify({ v: 1, bots: ["a"], pad: "x".repeat(8 * 1024 * 1024) });
      for (const body of [under, over]) {
        const [theirs, ours] = await fetchBoth(found, "owner", "POST", SCOPE, body);
        const [want, got] = [view(found.sides[0], theirs), view(found.sides[1], ours)];
        if (want.body?.scope) { want.body.scope = got.body.scope = "<uuid>"; }
        assert.deepEqual(got, want, `${body.length} bytes`);
      }
    });

    await t.test("an unknown or forgotten scope is 409 on every route, and only the last eight are kept", async () => {
      for (const path of ["/api/cloud-send/chats", "/api/cloud-send/files", "/api/cloud-send/nothing", "/api/cloud-send/scope", "/api/cloud-send/copied"]) {
        for (const query of ["scope=", "scope=gone", "scope=%00", `scope=${"x".repeat(5000)}`]) {
          const [theirs, ours] = await fetchBoth(found, "owner", "GET", `${path}?${query}`);
          assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), `${path}?${query.slice(0, 20)}`);
        }
      }
      const kept = [];
      for (let made = 0; made < 9; made++) kept.push(await scopeOf(found, "owner", [ids.one, ids.two].slice(0, 1 + (made % 2))));
      const statuses = [];
      for (const tokens of kept) statuses.push((await withScope(found, "owner", "GET", "/api/cloud-send/chats?scope=TOKEN", tokens)).status);
      assert.deepEqual(statuses, [409, ...Array(8).fill(200)]);
      const a = await scopeOf(found, "owner", [ids.one]);
      const [first, second] = [await withScope(found, "owner", "GET", "/api/cloud-send/chats?scope=TOKEN&scope=gone", a), await withScope(found, "owner", "GET", "/api/cloud-send/chats?scope=gone&scope=TOKEN", a)];
      assert.deepEqual([first.status, second.status], [200, 409]);
    });

    await t.test("the conversations and rooms of a scope are those that go with its bots", async () => {
      const sets = [[ids.one], [ids.one, ids.two], [ids.three], [ids.three, ids.four], [ids.two, ids.four], [starter], [starter, ids.one], [ids.four], ["ghost"], [ids.one, "ghost"], everyone, [ids.one, ids.two, ids.three]];
      let rooms = 0;
      for (const bots of sets) {
        const tokens = await scopeOf(found, "owner", bots);
        for (const path of ["/api/cloud-send/chats?scope=TOKEN", "/api/cloud-send/chats?scope=TOKEN&attachments=1", `/api/cloud-send/chats?scope=TOKEN&bot=${ids.two}`, "/api/cloud-send/chats?scope=TOKEN&bot=not%20valid"]) {
          const seen = await withScope(found, "owner", "GET", path, tokens);
          assert.equal(seen.status, 200);
          rooms += seen.body.conversations.filter((entry) => entry.room).length + seen.body.rooms.length;
        }
      }
      assert.ok(rooms > 20, `${rooms} rooms seen`);
      const plain = await withScope(found, "owner", "GET", "/api/cloud-send/chats", []);
      assert.ok(plain.body.conversations.length > 5);
    });

    await t.test("the bot files listed are those of the scope's bots, and a part is read as without one", async () => {
      for (const side of found.sides) {
        for (const name of ["one", "two", "three"]) await put(side, `workspaces/${ids[name]}/${name}.txt`, name);
      }
      let listed = 0;
      for (const bots of [[ids.one], [ids.two, ids.three], [ids.four], ["ghost"], everyone]) {
        const tokens = await scopeOf(found, "owner", bots);
        for (const path of ["/api/cloud-send/files?scope=TOKEN", `/api/cloud-send/files?scope=TOKEN&bot=${ids.one}`, `/api/cloud-send/files?scope=TOKEN&path=workspaces/${ids.one}/one.txt&offset=0&length=10`]) {
          const seen = await withScope(found, "owner", "GET", path, tokens);
          assert.equal(seen.status, 200);
          listed += seen.body?.files?.length ?? 0;
        }
      }
      assert.ok(listed > 5, `${listed} files listed`);
    });

    await t.test("what is scoped does not change what another caller of the same scope may do", async () => {
      const tokens = await scopeOf(found, "owner", [ids.one]);
      for (const caller of found.who) {
        for (const path of ["/api/cloud-send/chats?scope=TOKEN", "/api/cloud-send/files?scope=TOKEN"]) {
          const [theirs, ours] = await Promise.all(found.sides.map((side, index) => whole(side, found.headers(caller, index), "GET", path.replaceAll("TOKEN", tokens[index]))));
          assert.deepEqual(masked(found.sides[1], ours), masked(found.sides[0], theirs), `${caller} ${path}`);
        }
      }
    });
  });
}
