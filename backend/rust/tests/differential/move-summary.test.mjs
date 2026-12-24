import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { SERVERS, fetchBoth } from "./cloud-send-callers.mjs";
import { firstDiff, put, start, view, whole } from "./move-manifest-rig.mjs";

const ROOT = "/api/cloud-send";
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

function asker(found) {
  return async (caller, method, path, body, label = "") => {
    const [theirs, ours] = await fetchBoth(found, caller, method, path, body);
    const [want, got] = [view(found.sides[0], theirs), view(found.sides[1], ours)];
    assert.deepEqual(got, want, `${caller} ${method} ${path} ${label} ${firstDiff(got, want)}`);
    return want;
  };
}

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`the summary of a move, format ${format}, ${server}`, { timeout: 1_200_000 }, async (t) => {
    const found = await start(t, format, config);
    const ask = asker(found);
    const ids = { starter: found.live.seeded.starter, ...found.live.ids };

    await t.test("every kind of caller is answered alike, on every method", async () => {
      for (const caller of found.who) {
        for (const path of [ROOT, `${ROOT}?move=1`, `${ROOT}?bot=${ids.one}`, `${ROOT}?item=bot:${ids.one}`]) await ask(caller, "GET", path);
        for (const method of ["POST", "PUT", "PATCH", "DELETE"]) await ask(caller, method, ROOT, "{}");
      }
    });

    if (server !== "one owner") return;

    await t.test("what each query asks for", async () => {
      const seen = {};
      for (const path of [ROOT, `${ROOT}?move=1`, `${ROOT}?move=0`, `${ROOT}?move=true`, `${ROOT}?bot=${ids.one}`, `${ROOT}?bot=${ids.one}&move=1`, `${ROOT}?bot=nobody`, `${ROOT}?bot=a%20b`,
        `${ROOT}?item=bot:${ids.one}`, `${ROOT}?item=bot:${ids.five}`, `${ROOT}?item=bot:${ids.six}`, `${ROOT}?item=bot:${ids.two}`, `${ROOT}?item=bot:${ids.three}`, `${ROOT}?item=setting:language`, `${ROOT}?item=setting:profile&move=1`,
        `${ROOT}?item=bot:nobody`, `${ROOT}?item=skill:x`, `${ROOT}?item=`, `${ROOT}?item=bot:${"z".repeat(129)}`, `${ROOT}?bot=${ids.one}&item=bot:${ids.two}`, `${ROOT}?bot=${ids.one}&bot=${ids.two}`])
        seen[path] = (await ask("owner", "GET", path)).body;
      const plain = seen[ROOT];
      assert.equal(plain.chats, 1);
      assert.equal(plain.vault, 1);
      assert.ok(plain.items.length > 3);
      assert.equal(seen[`${ROOT}?item=bot:${ids.one}`].items.length, 1);
      assert.ok(Object.keys(seen[`${ROOT}?move=1`].items.find((item) => item.key === `bot:${ids.one}`).parts).length > Object.keys(plain.items.find((item) => item.key === `bot:${ids.one}`).parts).length);
    });

    await t.test("a bot a copy made is answered with what it was made with", async () => {
      const made = (value) => JSON.stringify({ v: 1, bots: { [ids.one]: value, [ids.two]: { parts: [1] }, [ids.three]: { at: 1 } } });
      const item = `${ROOT}?item=bot:${ids.one}`;
      const ofThree = `${ROOT}?item=bot:${ids.three}`;
      let seen = (await ask("owner", "GET", item, undefined, "no file")).body;
      assert.equal("made" in seen.items[0], false);
      for (const [label, content] of [["parts", made({ parts: { name: "abc", look: "-" }, at: 1 })], ["no parts", made({ at: 1 })], ["parts that are no record", made({ parts: "x" })],
        ["a list of parts", made({ parts: ["a"] })], ["empty parts", made({ parts: {} })], ["a null entry", made(null)], ["bots that are a list", JSON.stringify({ bots: [] })], ["no bots", "{}"], ["not json", "{"], ["a list", "[]"], ["empty", ""]]) {
        await put(found, "cloud-copy-made.json", content);
        seen = (await ask("owner", "GET", item, undefined, label)).body;
        assert.equal("made" in seen.items[0], ["parts", "empty parts", "a list of parts"].includes(label), label);
        await ask("owner", "GET", ofThree, undefined, label);
        await ask("owner", "GET", `${ROOT}?item=setting:language`, undefined, label);
        await ask("owner", "GET", ROOT, undefined, label);
      }
    });

    await t.test("a scope of bots limits the summary, as for the manifest", async () => {
      const tokens = [];
      for (const [index, side] of found.sides.entries()) {
        const made = await found.ask(side, index, "owner", "POST", "/api/cloud-send/scope", JSON.stringify({ v: 1, bots: [ids.one, ids.two] }));
        assert.match(made.body.scope, UUID);
        tokens.push(made.body.scope);
      }
      for (const query of ["", "&move=1", `&item=bot:${ids.one}`, `&bot=${ids.two}`]) {
        const [theirs, ours] = await Promise.all(found.sides.map((side, index) => whole(side, found.headers("owner", index), "GET", `${ROOT}?scope=${tokens[index]}${query}`)));
        const [want, got] = [view(found.sides[0], theirs), view(found.sides[1], ours)];
        assert.deepEqual(got, want, `${query} ${firstDiff(got, want)}`);
      }
      await ask("owner", "GET", `${ROOT}?scope=gone`);
    });

    await t.test("what Rust does not keep is refused whole where a file of it holds something", async () => {
      await put(found, join("skill-state", ids.two, "skills.json"), "{}");
      const [, skills] = await fetchBoth(found, "owner", "GET", ROOT);
      assert.equal(skills.status, 501);
    });
  });
}
