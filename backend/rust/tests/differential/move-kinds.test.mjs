import assert from "node:assert/strict";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { hostname } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { SERVERS, callers, fetchBoth, view } from "./cloud-send-callers.mjs";

const KIND = "/api/cloud-send/kind";
const owner = "admin phone";
const hook = (id, bot, name) => ({
  id, endpointId: `end-${id}`, name, prompt: "p", botId: bot, runOn: "maus", enabled: true, createdAt: 1, updatedAt: 1, deliveryCount: 0, secretHash: "a".repeat(64),
});
const appEvent = (id, bot, name) => ({
  id, name, prompt: "p", botId: bot, runOn: "maus", enabled: true, app: "gmail", appName: "Gmail", event: "GMAIL_NEW_GMAIL_MESSAGE",
  eventName: "New email", delivery: "instant", accountId: "acc-1", config: {}, remote: { state: "pending" }, received: 0, filtered: 0, createdAt: 1, updatedAt: 1,
});
const arrange = `
  store.setChiefOfStaff(bots.one);
  store.patchBot(bots.one, { pinned: true, managedSections: ["Sales"], sidebarHidden: true, welcomed: true });
  store.patchBot(bots.two, { hidden: true, projects: [{ id: "proj-1", name: "Launch", emoji: "x" }], playbooks: [], assignedSkills: ["some-skill"], fallback: [{ instanceId: "claude", model: "claude-sonnet-5" }] });
  store.patchBot(bots.three, { hidden: null, pinned: false });
`;
const NAMES = ["one", "two", "three"];

/** Masked: the name of the computer, which is the host's, never printed in evidence. */
function masked(side, answer) {
  const seen = view(side, answer);
  if (seen.body?.computer) seen.body.computer = seen.body.computer === hostname().replace(/\.local$/iu, "") ? "<computer>" : seen.body.computer;
  return seen;
}

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`what only a move carries, asked by key, format ${format}, ${server}`, { timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, {
      names: NAMES, arrange, config,
      files: (ids) => ({
        "webhooks.json": { version: 1, deliveries: [], webhooks: [hook("hook-one", ids.one, "Orders")] },
        "app-triggers.json": { version: 1, pollerId: "poller-0001", cursor: 0, attempts: [], deleted: [], triggers: [appEvent("event-one", ids.one, "Mail")] },
        "routines.json": { version: 1, routines: [{ id: "routine-one", name: "r", botId: ids.one, enabled: true, schedule: { type: "manual" } }], runs: [] },
      }),
    });
    const ids = found.live.ids;
    const ask = async (caller, method, path, body, label = "") => {
      const raw = body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body);
      const [theirs, ours] = await fetchBoth(found, caller, method, path, raw);
      const [want, got] = [masked(found.sides[0], theirs), masked(found.sides[1], ours)];
      assert.deepEqual(got, want, `${caller} ${method} ${path} ${raw?.slice(0, 100) ?? ""} ${label}`);
      return want;
    };

    await t.test("every kind of caller is answered alike, on every method", async () => {
      for (const caller of found.who) {
        for (const path of [`${KIND}?key=bot:${ids.one}`, `${KIND}?key=bot:ghost`, `${KIND}`, `${KIND}?key=webhook:nothing`, `${KIND}?key=app-event:nothing`]) {
          await ask(caller, "GET", path);
          await ask(caller, "DELETE", path);
        }
        for (const body of ["{}", undefined, "not json"]) await ask(caller, "PUT", KIND, body);
        for (const method of ["POST", "PATCH"]) await ask(caller, method, KIND, "{}");
      }
    });

    await t.test("a bot's own fields are what a move carries, as Node keeps them", async () => {
      let records = 0;
      for (const id of [ids.one, ids.two, ids.three, found.live.seeded.starter, "ghost", "x".repeat(128), "x".repeat(129)]) {
        const seen = await ask("owner", "GET", `${KIND}?key=bot:${id}`);
        if (seen.status === 200) {
          assert.ok(seen.body.computer, "the computer is named");
          records += Object.keys(seen.body.record).length;
        }
      }
      assert.ok(records > 8, `${records} fields seen`);
      await ask(owner, "GET", `${KIND}?key=bot:${ids.one}`, undefined, "phone");
    });

    await t.test("a key is taken or refused as Node does", async () => {
      const keys = [
        "", "bot", "bot:", "bot:a b", "bot:é", "bots:x", "BOT:x", " bot:x", "bot:x ", "bot:x\n", "routine:routine-x", "call:call-x", "webhook:webhook-x", "app-event:event-x", "imported-skill:some-skill",
        "imported-skill:Some", "library-skill:some-skill", "library-skill:a--b", "library-skill:-a", "library-skill:a-", `library-skill:${"a".repeat(64)}`, `library-skill:${"a".repeat(65)}`, "library-skill:a_b",
        "bot:a:b", "bot:%20", "bot:a/b", `bot:${"x".repeat(129)}`,
      ];
      for (const key of keys) {
        for (const method of ["GET", "DELETE"]) {
          const [theirs, ours] = await fetchBoth(found, "owner", method, `${KIND}?key=${encodeURIComponent(key)}`);
          const [want, got] = [masked(found.sides[0], theirs), masked(found.sides[1], ours)];
          const skills = /^(imported|library)-skill:[a-z0-9]+(-[a-z0-9]+)*$/u.test(key) && key.length <= 78 && want.status === 404;
          if (skills) { assert.equal(got.status, 501, `${key}: skills are refused whole`); continue; }
          assert.deepEqual(got, want, `${method} ${key}`);
        }
      }
      await ask("owner", "GET", `${KIND}?key=bot:${ids.one}&key=bot:ghost`);
      await ask("owner", "GET", `${KIND}?key=bot:ghost&key=bot:${ids.one}`);
    });

    await t.test("a store that holds the id is refused whole by Rust, and nothing is read or removed", async () => {
      for (const [key, here] of [["webhook:hook-one", true], ["app-event:event-one", true], ["routine:routine-one", true], ["webhook:hook-two", false], ["app-event:event-two", false], ["call:call-one", false]]) {
        const [theirs, ours] = await fetchBoth(found, "owner", "GET", `${KIND}?key=${key}`);
        if (here) {
          assert.equal(ours.status, 501, key);
          assert.notEqual(theirs.status, 501);
        } else assert.deepEqual(masked(found.sides[1], ours), masked(found.sides[0], theirs), key);
      }
      const before = [0, 1].map((index) => readFileSync(join(found.sides[index].dir, "app-triggers.json"), "utf8"));
      const [theirs, ours] = await fetchBoth(found, "owner", "DELETE", `${KIND}?key=app-event:event-one`);
      assert.equal(ours.status, 501);
      assert.match(JSON.parse(ours.bytes.toString()).error, /not available on this server yet/u);
      assert.equal(theirs.status, 200);
      assert.equal(readFileSync(join(found.sides[1].dir, "app-triggers.json"), "utf8"), before[1], "Rust removed nothing");
      assert.equal(existsSync(join(found.sides[1].dir, "moved.json")), false);
    });

    await t.test("a body that is not Node's schema is refused as Node refuses it, and a good one is refused whole by Rust", async () => {
      const ok = { v: 1, key: "routine:x", dataDir: "/somewhere", record: {} };
      const bad = [
        { ...ok, record: undefined }, {},[], null, "x", 1, { ...ok, v: 2 }, { ...ok, v: "1" }, { ...ok, key: undefined }, { ...ok, key: 5 }, { ...ok, key: "x".repeat(201) }, { ...ok, key: "nothing" }, { ...ok, key: "bot:a b" },
        { ...ok, dataDir: "" }, { ...ok, dataDir: 5 }, { ...ok, dataDir: undefined }, { ...ok, dataDir: "d".repeat(4097) }, { ...ok, runs: "x" }, { ...ok, runs: Array(2001).fill(1) }, { ...ok, absent: "yes" },
        { ...ok, computer: 5 }, { ...ok, computer: "c".repeat(121) }, { ...ok, computer: "\u{1F600}".repeat(121) }, { ...ok, key: `bot:${"x".repeat(195)}` }, { ...ok, dataDir: "\u{1F600}".repeat(4097) }, { ...ok, sourceDefault: 1 }, { ...ok, copy: "true" }, { ...ok, first: null }, { ...ok, bringing: "x" }, { ...ok, bringing: ["a b"] },
        { ...ok, bringing: Array(10_001).fill("a") }, { ...ok, owned: 1 },
      ];
      for (const body of bad) await ask(owner, "PUT", KIND, body, "schema");
      for (const raw of ["", "not json", "{"]) await ask(owner, "PUT", KIND, raw, "raw");
      const good = [{ ...ok, computer: "\u{1F600}".repeat(120) }, { ...ok, dataDir: "\u{1F600}".repeat(4096) }, ok, { ...ok, runs: [], absent: true, computer: "Mac", sourceDefault: false, copy: true, first: true, bringing: ["a"], owned: true }, { ...ok, extra: 1 }];
      for (const body of good) {
        const [theirs, ours] = await fetchBoth(found, owner, "PUT", KIND, JSON.stringify(body));
        if (theirs.status === 403) { assert.deepEqual(masked(found.sides[1], ours), masked(found.sides[0], theirs), "not the owner's"); continue; }
        assert.equal(ours.status, 501, JSON.stringify(body).slice(0, 80));
        assert.notEqual(JSON.parse(theirs.bytes.toString()).error, "send { v: 1, key, dataDir, record }", "Node takes the same body");
      }
    });
  });
}
