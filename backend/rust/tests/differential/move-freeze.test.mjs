import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";
import { fixture, request, timeless } from "./bot-move-rest-harness.mjs";
import { SERVERS, callers, fetchBoth, view, whole } from "./cloud-send-callers.mjs";

const WRITES = readFileSync(fileURLToPath(new URL("../fixtures/write-routes.txt", import.meta.url)), "utf8").trim().split("\n");
const STILL = ["/api/move/", "/api/cloud-send/", "/api/auth/", "/api/workspace-backup/", "/api/cloud/", "/api/sync/", "/api/shared-computers/"];
const sample = (route) => route.replace(/\{\*?[a-z_]+\}/gu, "x").replace(/\/$/u, "/x");
const refusable = (route) => !STILL.some((prefix) => route.startsWith(prefix)) && route !== "/api/pair";
const url = "https://omb-t-1.fly.dev";

const INVALID = [
  "{\"cloud\":\"no\"}", "{\"cloud\":\" https://a.example\"}", "{\"cloud\":\"https://a.example \"}", "{\"cloud\":\"\"}", "{\"cloud\":null}", "{\"cloud\":5}",
  JSON.stringify({ cloud: `https://${"a".repeat(300)}.example` }), "{\"cloud\":\"https://a b.example\"}", "{\"cloud\":\"http://[::1\"}",
  "{\"place\":\"\"}", "{\"place\":\"   \"}", `{"place":"${"x".repeat(121)}"}`, JSON.stringify({ place: "😀".repeat(61) }), "{\"place\":7}", "{\"place\":null}",
  "[]", "null", "\"x\"", "5", "not json", "{", JSON.stringify({ cloud: url, padding: "x".repeat(5000) }),
];
const VALID = [
  "{}", JSON.stringify({ cloud: url }), JSON.stringify({ cloud: "https://omb.example/path?x=1#y", place: "  This Mac  " }), JSON.stringify({ place: "\u00a0Desk\u00a0" }),
  JSON.stringify({ place: "\ufeffDesk\ufeff" }), JSON.stringify({ place: "x".repeat(120) }), JSON.stringify({ place: "😀".repeat(60) }), JSON.stringify({ cloud: "a:b" }),
  JSON.stringify({ cloud: "mailto:x@y.example" }), JSON.stringify({ cloud: "file:///tmp/x" }), JSON.stringify({ cloud: "HTTP://EXAMPLE.com", unknown: 1 }),
  JSON.stringify({ cloud: `https://${"a".repeat(280)}.example` }), JSON.stringify({ place: "\u0085Desk" }),
];

const kept = (dir) => {
  try {
    const path = join(dir, "moved.json");
    return { mode: statSync(path).mode & 0o777, record: timeless(JSON.parse(readFileSync(path, "utf8"))) };
  } catch (error) {
    if (error.code === "ENOENT") return null;
    throw error;
  }
};
const strays = (dir) => readdirSync(dir).filter((name) => name.startsWith("moved.json.") || name.endsWith(".tmp"));

for (const format of [2, 3]) {
  test(`the move's freeze matches pinned Node on format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const f = await fixture(t, format, { names: ["one"] });
    const agree = (label) => assert.deepEqual([kept(f.live.rust.dir)], [kept(f.live.node.dir)], `moved.json ${label}`);
    const state = (label) => f.both("GET", "/api/move/freeze", undefined, { label });
    const post = (body) => f.both("POST", "/api/move/freeze", body);
    const thaw = (body = "{}") => f.both("DELETE", "/api/move/freeze", body);

    await t.test("a server that was never moved says so, and lifting changes nothing", async () => {
      assert.deepEqual((await state("start")).rust.body, { frozen: false });
      assert.equal((await thaw()).rust.status, 200);
      agree("after a lift that had nothing to lift");
      assert.equal(kept(f.live.rust.dir), null);
    });

    await t.test("each body is taken or refused as Node does, a refusal changes nothing, and a freeze writes the same marker", async () => {
      let taken = 0;
      for (const body of [...INVALID, ...VALID]) {
        const { rust: ours } = await post(body);
        if (ours.status === 200) {
          taken++;
          agree(body.slice(0, 80));
          await state(body.slice(0, 80));
          await thaw();
          agree("lifted");
        } else {
          assert.equal(ours.body.error?.startsWith("send {") || ours.status === 413 || ours.status === 400, true, body.slice(0, 80));
        }
        assert.equal(kept(f.live.rust.dir), null, body.slice(0, 80));
      }
      assert.ok(taken >= 8 && taken < INVALID.length + VALID.length - 8, `${taken} taken`);
      await post("");
      await thaw();
      for (const body of ["{\"automations\":\"on\"}", "{\"automations\":5}", "[]", "null", "nope"]) await thaw(body);
      assert.deepEqual((await state("after")).rust.body, { frozen: false });
    });

    await t.test("a freeze is private, whole, and asked again changes nothing", async () => {
      await post(JSON.stringify({ cloud: url, place: "Desk" }));
      assert.equal(kept(f.live.rust.dir).mode, 0o600);
      assert.deepEqual(strays(f.live.rust.dir), []);
      const before = readFileSync(join(f.live.rust.dir, "moved.json"), "utf8");
      await post(JSON.stringify({ cloud: "https://other.example" }));
      assert.equal(readFileSync(join(f.live.rust.dir, "moved.json"), "utf8"), before);
      assert.deepEqual((await state("frozen")).rust.body, { frozen: true, cloud: url, place: "Desk" });
      await thaw();
      await thaw();
      await post(JSON.stringify({ cloud: url }));
    });

    await t.test("a frozen server refuses every change a route here makes, and still takes the move's own", async () => {
      const refused = [];
      const differ = [];
      for (const route of WRITES.filter(refusable)) {
        const path = sample(route);
        for (const method of ["POST", "PUT", "PATCH", "DELETE"]) {
          const sent = method === "DELETE" ? {} : { body: "{}" };
          const [theirs, ours] = await Promise.all([f.live.node, f.live.rust].map((side) => request(side.url, path, { method, headers: { "content-type": "application/json", ...f.ownerHeaders(side.url) }, ...sent })));
          if (theirs.body?.code === "moved") refused.push(`${method} ${path}`);
          if (ours.status !== theirs.status || ours.body?.code !== theirs.body?.code) differ.push(`${method} ${path}: Node ${theirs.status} ${theirs.body?.code}, here ${ours.status} ${ours.body?.code}`);
        }
      }
      assert.deepEqual(differ, []);
      assert.ok(refused.length > 150, `${refused.length} refusals`);
      for (const route of WRITES.filter((one) => !refusable(one))) {
        for (const method of ["POST", "PUT", "PATCH", "DELETE"]) {
          const ours = await request(f.live.rust.url, sample(route), { method, headers: { "content-type": "application/json", ...f.ownerHeaders(f.live.rust.url) }, ...(method === "DELETE" ? {} : { body: "{}" }) });
          assert.notEqual(ours.body?.code, "moved", `${method} ${route}`);
        }
      }
    });

    await t.test("a server frozen is frozen after a restart, and one lifted is not", async () => {
      const probe = async (label) => {
        await state(label);
        await f.both("POST", "/api/bots/x/messages", "{}");
        for (const side of [f.live.node, f.live.rust]) assert.equal((await request(side.url, "/api/bots?messages=0", { headers: f.ownerHeaders(side.url) })).status, 200, "a read still answers");
        agree(label);
      };
      await thaw();
      await post(JSON.stringify({ cloud: url, place: "Desk" }));
      await f.reboot();
      assert.equal((await state("restart")).rust.body.frozen, true);
      await probe("after a restart");
      await thaw();
      await f.reboot();
      assert.deepEqual((await state("lifted")).rust.body, { frozen: false });
      const again = await request(f.live.rust.url, "/api/bots/x/messages", { method: "POST", headers: { "content-type": "application/json", ...f.ownerHeaders(f.live.rust.url) }, body: "{}" });
      assert.notEqual(again.body?.code, "moved", "a lifted server takes writes again");
    });

    await t.test("a crash after the freeze keeps it, and one before leaves a server that is not frozen", async () => {
      const stray = join(f.live.rust.dir, `moved.json.1.${randomBytes(8).toString("hex")}`);
      writeFileSync(stray, "{\"v\":1");
      f.live.rust.child.kill("SIGKILL");
      await once(f.live.rust.child, "exit");
      f.live.rust.lines.close();
      f.live.rust = await f.startRust(f.live.rust.dir);
      assert.deepEqual((await request(f.live.rust.url, "/api/move/freeze", { headers: f.ownerHeaders(f.live.rust.url) })).body, { frozen: false });
      await post(JSON.stringify({ cloud: url }));
      f.live.rust.child.kill("SIGKILL");
      await once(f.live.rust.child, "exit");
      f.live.rust.lines.close();
      f.live.rust = await f.startRust(f.live.rust.dir);
      assert.deepEqual((await request(f.live.rust.url, "/api/move/freeze", { headers: f.ownerHeaders(f.live.rust.url) })).body, { frozen: true, cloud: url });
      await thaw();
    });

    await t.test("a marker that is not readable still freezes and names nothing", async () => {
      for (const text of ["{\"cloud\":", "[]", "{\"cloud\":5,\"place\":null}", ""]) {
        for (const side of [f.live.node, f.live.rust]) writeFileSync(join(side.dir, "moved.json"), text);
        await f.reboot();
        assert.deepEqual((await state(text)).rust.body, { frozen: true });
        await thaw();
      }
    });
  });
}

for (const format of [2, 3]) {
  test(`each opens the folder the other froze, on format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const f = await fixture(t, format, { names: ["one"] });
    await f.both("POST", "/api/move/freeze", JSON.stringify({ cloud: url, place: "Desk" }));
    await f.cross();
    assert.deepEqual((await f.both("GET", "/api/move/freeze")).rust.body, { frozen: true, cloud: url, place: "Desk" });
    await f.both("POST", "/api/bots/x/messages", "{}");
    assert.deepEqual([kept(f.live.rust.dir)], [kept(f.live.node.dir)]);
    await f.both("DELETE", "/api/move/freeze", "{}");
    assert.deepEqual(kept(f.live.rust.dir), null);
    assert.deepEqual([f.live.rust.dir === f.root].filter(Boolean), []);
  });
}

const ASKS = [
  ["GET", "/api/move/freeze"], ["POST", "/api/bots/x/messages", "{}"], ["PUT", "/api/config", "{}"], ["PATCH", "/api/bots/x", "{}"], ["DELETE", "/api/bots/x"],
  ["POST", "/api/groups/x/messages", "{}"], ["POST", "/api/pair", "{}"], ["POST", "/api/auth/logout", "{}"], ["POST", "/api/cloud-send/chats/verify", "{}"],
  ["POST", "/api/cloud-send", "{}"], ["GET", "/api/health"], ["GET", "/api/bots/x"], ["OPTIONS", "/api/bots/x"],
];

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`a frozen server answers every caller as Node does, format ${format}, ${server}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const companionToken = randomBytes(32).toString("base64url");
    const found = await callers(t, format, { names: ["one"], config, companionToken });
    const phone = { "x-openmausbot-companion": "1", "x-openmausbot-companion-device": "phone-1", "x-openmausbot-companion-auth": companionToken };
    const sweep = async (label, frozen) => {
      const seen = new Set();
      const differ = [];
      const stricter = [];
      for (const caller of [...found.who, "companion phone"]) {
        for (const [method, path, body] of ASKS) {
          const answers = await Promise.all(found.sides.map((side, i) => whole(side, caller === "companion phone" ? phone : found.headers(caller, i), method, path, body)));
          const words = answers.map((answer) => `${answer.status} ${JSON.parse(answer.bytes.toString() || "{}").code ?? ""}`);
          seen.add(words[0]);
          if (!frozen) {
            assert.ok(!/^(409 moved|410 home_moved)/.test(words[1]), `${label}: ${caller} ${method} ${path} here ${words[1]}`);
          } else if (caller === "companion phone" && !words[0].startsWith("410") && !(method === "GET" && path === "/api/health")) {
            assert.equal(words[1], "410 home_moved", `${caller} ${method} ${path}`);
            stricter.push(`${method} ${path}: Node ${words[0].trim()}`);
          } else if (/^(409 moved|410 home_moved)/.test(words[0]) || /^(409 moved|410 home_moved)/.test(words[1])) {
            if (JSON.stringify(view(found.sides[1], answers[1])) !== JSON.stringify(view(found.sides[0], answers[0]))) differ.push(`${caller} ${method} ${path}: Node ${words[0]}, here ${words[1]}`);
          }
        }
      }
      assert.deepEqual(differ, [], label);
      if (frozen) {
        const refusedByNode = (path) => stricter.filter((line) => line.startsWith(path)).length;
        assert.equal(stricter.length, refusedByNode("GET /api/move/freeze") + refusedByNode("POST /api/pair") + refusedByNode("POST /api/auth/logout") + refusedByNode("POST /api/cloud-send") + refusedByNode("GET /api/bots/x") + refusedByNode("OPTIONS /api/bots/x"), stricter.join("; "));
        assert.ok(stricter.length > 0 || server !== "one owner", "a companion phone is told where the bots went on every route it may not use");
      }
      return seen;
    };
    const before = await sweep("before", false);
    assert.ok(!before.has("409 moved") && !before.has("410 home_moved"));
    const [theirs, ours] = await fetchBoth(found, "owner", "POST", "/api/move/freeze", JSON.stringify({ cloud: url }));
    assert.deepEqual([ours.status, theirs.status], [200, 200]);
    const seen = await sweep("frozen", true);
    assert.ok(seen.has("409 moved"), [...seen].join());
    if (server === "one owner") assert.ok(seen.has("410 home_moved"), [...seen].join());
    for (const path of ["/", "/settings", "/pair", "/desktop-viewer", "/chats/x"]) {
      const answers = await Promise.all(found.sides.map((side, i) => fetch(side.url + path, { headers: found.headers("owner", i), redirect: "manual" })));
      assert.deepEqual(answers.map((a) => [a.status, a.headers.get("location"), a.headers.get("cache-control")]).reverse()[0], [302, "/home", "no-store"], path);
      assert.deepEqual(answers.map((a) => a.status), [302, 302], path);
    }
    for (const path of ["/home", "/rail", "/point", "/assets/index-1a2b.js", "/favicon.svg", "/api/nothing", "/.well-known/x"]) {
      const answers = await Promise.all(found.sides.map((side, i) => fetch(side.url + path, { headers: found.headers("owner", i), redirect: "manual" })));
      assert.ok(answers.every((a) => a.status !== 302), path);
    }
  });
}
