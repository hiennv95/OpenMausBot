import assert from "node:assert/strict";
import { mkdir, rm, symlink, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { SERVERS, fetchBoth } from "./cloud-send-callers.mjs";
import { firstDiff, insertRows, put, start, view, whole } from "./move-manifest-rig.mjs";

const MANIFEST = "/api/cloud-send/manifest";
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

/** Masked: the disk's free bytes, which move between two reads. */
function masked(side, answer) {
  const seen = view(side, answer);
  if (seen.body?.space) seen.body.space = "disk";
  return seen;
}

function asker(found) {
  return async (caller, method, path, body, label = "") => {
    const raw = body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body);
    const [theirs, ours] = await fetchBoth(found, caller, method, path, raw);
    const [want, got] = [masked(found.sides[0], theirs), masked(found.sides[1], ours)];
    assert.deepEqual(got, want, `${caller} ${method} ${path} ${raw?.slice(0, 100) ?? ""} ${label} ${firstDiff(got, want)}`);
    return want;
  };
}

async function scopeOf(found, bots) {
  const tokens = [];
  for (const [index, side] of found.sides.entries()) {
    const made = await found.ask(side, index, "owner", "POST", "/api/cloud-send/scope", JSON.stringify({ v: 1, bots }));
    assert.equal(made.status, 200, JSON.stringify(made));
    assert.match(made.body.scope, UUID);
    tokens.push(made.body.scope);
  }
  return tokens;
}

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`the manifest of a move, format ${format}, ${server}`, { timeout: 1_200_000 }, async (t) => {
    const found = await start(t, format, config);
    const ask = asker(found);
    const ids = { starter: found.live.seeded.starter, ...found.live.ids };
    const everyone = Object.values(ids);

    await t.test("every kind of caller is answered alike, on every method", async () => {
      for (const caller of found.who) {
        for (const path of [MANIFEST, `${MANIFEST}?files=0`, `${MANIFEST}?bot=${ids.one}`]) await ask(caller, "GET", path);
        for (const method of ["POST", "PUT", "PATCH", "DELETE"]) await ask(caller, method, MANIFEST, "{}");
      }
    });

    if (server !== "one owner") return;

    await t.test("the whole manifest, with its bots, pictures, rooms, conversations and files", async () => {
      const seen = await ask("owner", "GET", MANIFEST);
      assert.equal(seen.status, 200);
      const { items, rooms, conversations, files } = seen.body;
      const bots = items.filter((item) => item.kind === "bot");
      assert.ok(bots.length >= 4, `${bots.length} bots`);
      assert.notEqual(bots.find((item) => item.id === ids.one).parts.picture, "-", "a stored picture is hashed by its bytes");
      assert.equal(bots.find((item) => item.id === ids.two).parts.picture, "-", "a picture that is not stored");
      assert.equal(bots.find((item) => item.id === ids.three).parts.picture, "-", "a picture that is not a name a bot may have");
      assert.ok(!bots.some((item) => item.id === ids.four), "a bot nobody used is left out");
      assert.ok(bots.some((item) => item.id === ids.seven), "a bot in a room is carried");
      assert.ok(rooms.length >= 2 && conversations.length >= 3, `${rooms.length} rooms, ${conversations.length} conversations`);
      assert.deepEqual(files.map((file) => file.path.split("/").slice(2).join("/")).sort(), ["b.md", "notes/a.txt"]);
      assert.ok(seen.body.items.some((item) => item.key === "setting:profile"));
    });

    await t.test("a bot has its parts hashed as Node hashes them, whatever the values are", async () => {
      for (const id of everyone) await ask("owner", "GET", `${MANIFEST}?bot=${id}`);
      for (const bot of ["ghost", "", "a b", "é", "x".repeat(128), "x".repeat(129), `${ids.one}%20`, `${ids.one}&bot=ghost`]) await ask("owner", "GET", `${MANIFEST}?bot=${bot}`);
      await ask("owner", "GET", `${MANIFEST}?bot=${ids.one}&bot=ghost`);
      await ask("owner", "GET", `${MANIFEST}?bot=ghost&bot=${ids.one}`);
    });

    await t.test("what is left out when it is not asked for", async () => {
      for (const flags of ["attachments=0", "files=0", "attachments=0&files=0", "attachments=1&files=1", "attachments=&files=", "attachments=00", "attachments=0&attachments=1", "attachments=1&attachments=0"]) {
        const seen = await ask("owner", "GET", `${MANIFEST}?${flags}`);
        const first = new URLSearchParams(flags).get("attachments");
        assert.equal("attachments" in seen.body, first !== "0", flags);
        assert.equal("files" in seen.body, new URLSearchParams(flags).get("files") !== "0", flags);
      }
    });

    await t.test("the rows of conversations name attachments, and the manifest lists them sorted, once", async () => {
      const mainThread = (await ask("owner", "GET", `/api/cloud-send/chats?bot=${ids.one}`)).body.conversations.find((entry) => entry.bot === ids.one);
      const names = ["zed-9.png", "b-1.png", "b-1.png", "Other.png", "no-ext", "a.jpeg", "é-1.png"];
      await insertRows(found, mainThread.threadId, [
        { id: "att-1", at: 4000, text: "pics", attachments: names.map((name) => ({ path: `__DIR__/attachments/${name}`, name })) },
        { id: "att-2", at: 4001, text: `<attached-image path="__DIR__/attachments/inline-2.png" name="x"/>` },
        { id: "att-3", at: 4002, text: "elsewhere", attachments: [{ path: "/tmp/attachments/outside-1.png", name: "o" }] },
      ]);
      const seen = await ask("owner", "GET", MANIFEST);
      assert.deepEqual(seen.body.attachments, ["Other.png", "a.jpeg", "b-1.png", "inline-2.png", "zed-9.png"]);
      const head = seen.body.conversations.find((entry) => entry.threadId === mainThread.threadId);
      assert.equal(head.rows, 5, "the row the bot began with, hello and the three inserted");
      assert.equal(head.newest, "att-3");
      await ask("owner", "GET", `${MANIFEST}?bot=${ids.one}`);
    });

    await t.test("a conversation's leaf is the one kept, an empty one as it is, and the newest otherwise", async () => {
      const thread = (await ask("owner", "GET", `/api/cloud-send/chats?bot=${ids.one}`)).body.conversations.find((entry) => entry.bot === ids.one).threadId;
      for (const leaf of ["att-1", "", null]) {
        for (const side of found.sides) {
          const { DatabaseSync } = await import("node:sqlite");
          const db = new DatabaseSync(join(side.dir, "messages.db"));
          try { db.prepare("INSERT INTO thread_state (thread_id, active_leaf_id) VALUES (?, ?) ON CONFLICT(thread_id) DO UPDATE SET active_leaf_id = excluded.active_leaf_id").run(thread, leaf); } finally { db.close(); }
        }
        const seen = await ask("owner", "GET", MANIFEST, undefined, `leaf ${JSON.stringify(leaf)}`);
        assert.equal(seen.body.conversations.find((entry) => entry.threadId === thread).leaf, leaf ?? "att-3");
      }
    });

    await t.test("a move of some bots carries only their conversations and the rooms that go with all of their bots", async () => {
      for (const chosen of [[ids.one], [ids.seven, ids.two], [ids.one, ids.two, ids.seven], everyone, [ids.starter], ["ghost"]]) {
        const tokens = await scopeOf(found, chosen);
        const [theirs, ours] = await Promise.all(found.sides.map((side, index) => whole(side, found.headers("owner", index), "GET", `${MANIFEST}?scope=${tokens[index]}`)));
        assert.deepEqual(masked(found.sides[1], ours), masked(found.sides[0], theirs), `scope ${chosen.length} ${firstDiff(masked(found.sides[1], ours), masked(found.sides[0], theirs))}`);
        const [theirsBot, oursBot] = await Promise.all(found.sides.map((side, index) => whole(side, found.headers("owner", index), "GET", `${MANIFEST}?scope=${tokens[index]}&bot=${ids.one}`)));
        assert.deepEqual(masked(found.sides[1], oursBot), masked(found.sides[0], theirsBot), "scope and bot");
      }
      const [gone] = await fetchBoth(found, "owner", "GET", `${MANIFEST}?scope=${"0".repeat(8)}-0000-0000-0000-${"0".repeat(12)}`);
      assert.equal(gone.status, 409);
    });

    await t.test("a bot's picture is read once, as Node does: its hash is kept for as long as the server runs", async () => {
      const before = (await ask("owner", "GET", MANIFEST)).body.items.find((item) => item.id === ids.one).parts.picture;
      assert.notEqual(before, "-");
      for (const side of found.sides) await rm(join(side.dir, "attachments", "face-1.png"));
      const after = (await ask("owner", "GET", MANIFEST, undefined, "after the picture's file went")).body.items.find((item) => item.id === ids.one).parts.picture;
      assert.equal(after, before);
    });

    await t.test("a bot's folders are listed as the files route lists them, links never followed", async () => {
      await put(found, `workspaces/${ids.two}/real.txt`, "real");
      for (const side of found.sides) {
        await symlink(join(side.dir, `workspaces/${ids.two}/real.txt`), join(side.dir, `workspaces/${ids.two}/link.txt`));
        await mkdir(join(side.dir, `workspaces/${ids.two}/node_modules/x`), { recursive: true });
        await writeFile(join(side.dir, `workspaces/${ids.two}/node_modules/x/y.js`), "x");
      }
      const seen = await ask("owner", "GET", MANIFEST);
      assert.ok(seen.body.files.some((file) => file.path.endsWith("/real.txt")));
      assert.ok(!seen.body.files.some((file) => file.path.endsWith("link.txt") || file.path.includes("node_modules")));
    });

    await t.test("what Rust does not keep is refused whole where any file of it holds something", async () => {
      const refused = async (label, lay, undo) => {
        await lay();
        const ours = (await fetchBoth(found, "owner", "GET", MANIFEST))[1];
        assert.equal(ours.status, 501, label);
        assert.match(JSON.parse(ours.bytes.toString()).error, /not available on this server yet/u);
        await undo();
      };
      const both = (name, content) => async () => { await put(found, name, content); };
      const gone = (name) => async () => { for (const side of found.sides) await rm(join(side.dir, name), { recursive: true, force: true }); };
      const cases = [
        ["skills for every bot", () => put(found, "skills-for-all-bots/mine/store.json", "{}"), gone("skills-for-all-bots")],
        ["a login", both("logins.json.enc", "x"), gone("logins.json.enc")],
        ["a saved secret", both("member-secrets.json.enc", "x"), gone("member-secrets.json.enc")],
        ["a routine", both("routines.json", JSON.stringify({ version: 1, routines: [{ id: "r1", name: "r", botId: ids.one, enabled: true, schedule: { type: "manual" } }], runs: [] })), gone("routines.json")],
        ["a finished run", both("routines.json", JSON.stringify({ version: 1, routines: [], runs: [{ id: "run-1", routineId: "r1", status: "completed", botId: ids.one }] })), gone("routines.json")],
        ["a call", both("calendar-calls.json", JSON.stringify({ version: 1, calls: [{ id: "c1" }] })), gone("calendar-calls.json")],
        ["a webhook", both("webhooks.json", JSON.stringify({ version: 1, deliveries: [], webhooks: [{ id: "w1" }] })), gone("webhooks.json")],
        ["an app event", both("app-triggers.json", JSON.stringify({ version: 1, triggers: [{ id: "e1" }] })), gone("app-triggers.json")],
        ["a store that cannot be read", both("routines.json", "not json"), gone("routines.json")],
        ["a mailbox", both("email.json.enc", "x"), gone("email.json.enc")],
        ["a team's context", both("section-contexts.json", "{}"), gone("section-contexts.json")],
      ];
      for (const [label, lay, undo] of [["a skills folder in a workspace", () => put(found, `workspaces/${ids.two}/skills/x`, ""), gone(`workspaces/${ids.two}/skills`)],
        ["an imported skill no index names", () => put(found, "imported-skills/x/SKILL.md", "x"), gone("imported-skills")],
        ["a skill state with no skill", () => put(found, `skill-state/${ids.one}/skills.json`, "{}"), gone(`skill-state/${ids.one}`)],
        ["a library with no skill", () => put(found, "skills-library/index.json", "{}"), gone("skills-library")]]) {
        await lay();
        await ask("owner", "GET", MANIFEST, undefined, label);
        await undo();
      }
      for (const [label, lay, undo] of cases) await refused(label, lay, undo);
      await ask("owner", "GET", MANIFEST, undefined, "after every refusal was undone");
    });

    await t.test("the person's own skills, and a setting Node would read differently, are refused whole", async () => {
      const read = (side) => import("node:fs/promises").then((fs) => fs.readFile(join(side.dir, "config.json"), "utf8"));
      const original = await read(found.sides[1]);
      try {
        for (const [label, patch] of [["the person's own skills", { features: { claudeUserSkills: true } }], ["a language that is no text", { language: 5 }], ["a profile that is no record", { profile: "Ada" }],
          ["a picture of the profile that is no stored one", { profile: { avatarUrl: "https://example.test/x.png" } }]]) {
          await writeFile(join(found.sides[1].dir, "config.json"), JSON.stringify({ ...JSON.parse(original), ...patch }));
          const [, ours] = await fetchBoth(found, "owner", "GET", MANIFEST);
          assert.equal(ours.status, 501, label);
        }
      } finally { await writeFile(join(found.sides[1].dir, "config.json"), original); }
    });
  });
}

const hook = (id, bot) => ({ id, endpointId: `end-${id}`, name: "Orders", prompt: "p", botId: bot, runOn: "maus", enabled: true, createdAt: 1, updatedAt: 1, deliveryCount: 0, secretHash: "a".repeat(64) });
const appEvent = (id, bot) => ({
  id, name: "Mail", prompt: "p", botId: bot, runOn: "maus", enabled: true, app: "gmail", appName: "Gmail", event: "GMAIL_NEW_GMAIL_MESSAGE",
  eventName: "New email", delivery: "instant", accountId: "acc-1", config: {}, remote: { state: "pending" }, received: 0, filtered: 0, createdAt: 1, updatedAt: 1,
});

for (const format of [2, 3]) {
  test(`a server whose automations Rust does not run is refused whole where Node lists them, format ${format}`, { timeout: 900_000 }, async (t) => {
    const found = await start(t, format, () => ({}), { files: (ids) => ({
      "webhooks.json": { version: 1, deliveries: [], webhooks: [hook("hook-one", ids.one)] },
      "app-triggers.json": { version: 1, pollerId: "poller-0001", cursor: 0, attempts: [], deleted: [], triggers: [appEvent("event-one", ids.one)] },
      "routines.json": { version: 1, routines: [{ id: "routine-one", name: "r", botId: ids.one, enabled: true, schedule: { type: "manual" } }], runs: [] },
    }) });
    const [theirs, ours] = await fetchBoth(found, "owner", "GET", MANIFEST);
    assert.equal(theirs.status, 200);
    const keys = JSON.parse(theirs.bytes.toString()).automations.map((entry) => entry.key).sort();
    assert.ok(keys.includes("app-event:event-one") && keys.includes("webhook:hook-one"), `Node lists the automations: ${keys}`);
    assert.equal(ours.status, 501);
    const root = await fetchBoth(found, "owner", "GET", "/api/cloud-send?move=1");
    assert.equal(root[0].status, 200);
  });
}

const eventRoutine = (id, bot) => ({ id, name: "On event", prompt: "p", target: "bot", botId: bot, runOn: "maus", enabled: true, schedule: { type: "event" }, durationMinutes: 5, nextRunAt: null, createdAt: 1, updatedAt: 1 });

for (const format of [2, 3]) {
  test(`an event routine kept only in its own file is listed by Node and refuses Rust whole, format ${format}`, { timeout: 900_000 }, async (t) => {
    const found = await start(t, format, () => ({}), { files: (ids) => ({
      "routines-events.json": { version: 1, routines: [eventRoutine("routine-event", ids.one)], runs: [], routineRequestReceipts: [], webhookRunReceipts: [] },
    }) });
    for (const path of [MANIFEST, "/api/cloud-send?move=1"]) {
      const [theirs, ours] = await fetchBoth(found, "owner", "GET", path);
      assert.equal(theirs.status, 200, path);
      const listed = JSON.parse(theirs.bytes.toString()).automations ?? [];
      if (path === MANIFEST) assert.ok(listed.some((entry) => entry.key === "routine:routine-event"), `Node lists it: ${JSON.stringify(listed)}`);
      assert.equal(ours.status, 501, path);
    }
  });
}

for (const format of [2, 3]) {
  test(`a connector or a language in the settings, format ${format}`, { timeout: 900_000 }, async (t) => {
    const settings = { language: "fr", profile: { name: "Ada", email: "ada@example.test", aboutMe: "I like tea" } };
    const same = await start(t, format, () => settings);
    await asker(same)("owner", "GET", MANIFEST, undefined, "a language and a profile");
    const items = (await asker(same)("owner", "GET", `${MANIFEST}?files=0`)).body.items;
    assert.notEqual(items.find((item) => item.key === "setting:language").parts.value, "-");
    assert.notEqual(items.find((item) => item.key === "setting:profile").parts.about, "-");
    const fake = ["fake", "key"].join("-");
    const connector = await start(t, format, () => ({
      mcpServers: { files: { command: "mcp-files", args: [], enabled: false }, web: { url: "https://mcp.example.test" }, "Not Valid": { command: "x" } },
      openaiCompat: { key: fake }, opencodeGo: { apiKey: fake }, groq: { key: fake, url: "http://localhost:9" },
      composio: { apiKey: fake, userId: "user-1" },
    }));
    const listed = await asker(connector)("owner", "GET", MANIFEST, undefined, "connections");
    assert.deepEqual(listed.body.connections, ["composio", "key:openaiCompat", "key:opencodeGo", "mcp:files", "mcp:web"]);
    const personal = await start(t, format, () => ({ composio: { apiKey: ["uak", fake].join("_"), userId: "user-1" } }));
    const [, ours] = await fetchBoth(personal, "owner", "GET", MANIFEST);
    assert.equal(ours.status, 501, "a personal key may or may not be connected, which Rust cannot say");
  });
}
