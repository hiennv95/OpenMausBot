// `POST /api/cloud-send/automations-off` and lifting a freeze with every automation off: the same stores on pinned Node
// and on Rust, the answers and what each store holds afterwards compared.
import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { callers, fetchBoth, view } from "./cloud-send-callers.mjs";

const OFF = "/api/cloud-send/automations-off";
const owner = "admin phone";
const FILES = ["routines.json", "webhooks.json", "calendar-calls.json", "app-triggers.json", "waits.json"];
const hook = (id, bot, enabled) => ({
  id, endpointId: `end-${id}`, name: id, prompt: "p", botId: bot, runOn: "maus", enabled, createdAt: 1, updatedAt: 1, deliveryCount: 0, secretHash: "a".repeat(64),
});
const routine = (id, bot, enabled) => ({
  id, name: id, prompt: "p", botId: bot, target: "bot", runOn: "maus", enabled, schedule: { type: "daily", time: "09:00" }, durationMinutes: 30, createdAt: 1, updatedAt: 1,
});
const call = (id, bot, nextRunAt) => ({
  id, name: id, description: "", botIds: [bot], schedule: { type: "daily", time: "09:00" }, durationMinutes: 30, attachments: [], nextRunAt, createdAt: 1, updatedAt: 1,
});
const trigger = (id, bot) => ({
  id, botId: bot, name: id, prompt: "p", app: "gmail", event: "GMAIL_NEW_GMAIL_MESSAGE", eventName: "New mail", accountId: "acct", config: {}, runOn: "maus", enabled: true,
  remote: { state: "pending" }, createdAt: 1, updatedAt: 1,
});
const seeded = (ids) => ({
  "routines.json": { version: 1, routines: [routine("r-on", ids.one, true), routine("r-off", ids.one, false), routine("r-other", ids.one, true)], runs: [] },
  "webhooks.json": { version: 1, deliveries: [], webhooks: [hook("w-on", ids.one, true), hook("w-off", ids.one, false)] },
  "calendar-calls.json": { version: 1, calls: [call("c-due", ids.one, 4102444800000), call("c-off", ids.one, null)] },
  "app-triggers.json": { version: 1, pollerId: "poller-abc123", cursor: 0, triggers: [trigger("t-on", ids.one)], attempts: [], deleted: [] },
});

const stored = (side) => Object.fromEntries(FILES.map((name) => [name, existsSync(join(side.dir, name))
  ? JSON.parse(readFileSync(join(side.dir, name), "utf8"), (key, value) => (/^(updatedAt|nextRunAt|syncedAt)$/u.test(key) && typeof value === "number" ? "<ms>" : value))
  : null]));

for (const format of [2, 3]) {
  test(`the automations a computer brought stop on My Cloud, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: ["one"], files: seeded });
    const ask = async (caller, method, body) => {
      const [theirs, ours] = await fetchBoth(found, caller, method, OFF, body === undefined ? undefined : JSON.stringify(body));
      const want = view(found.sides[0], theirs);
      assert.deepEqual(view(found.sides[1], ours), want, `${caller} ${method} ${JSON.stringify(body)}`);
      return want;
    };
    for (const caller of found.who) {
      await ask(caller, "POST", {});
      await ask(caller, "GET");
    }
    for (const body of [{ v: 2, keys: [] }, { v: 1, keys: "x" }, { v: 1, keys: ["wait:a"] }, { v: 1, keys: ["routine:a b"] }, { v: 1, keys: [] }]) await ask(owner, "POST", body);
    await ask(owner, "POST", { v: 1, keys: ["webhook:w-on", "webhook:w-off", "routine:r-on", "routine:r-off", "call:c-due", "call:c-off", "app-event:t-on", "routine:gone"] });
    assert.deepEqual(stored(found.sides[1]), stored(found.sides[0]));
    await ask(owner, "POST", { v: 1, keys: ["routine:r-on"] });
  });
}
