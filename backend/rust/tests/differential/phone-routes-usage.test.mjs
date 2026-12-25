import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { http } from "../../../../companion/test/e2e/rig.ts";
import { call, JSON_HEADERS, rig, TOPOLOGIES } from "./companion-rig.mjs";

const skip = process.platform === "win32";
const RANGE = "from=2026-01-01&to=2026-01-31";
const CAPS = { stops: "everything", server: { usd: 5, tokens: 0 }, bots: {} };

const parsed = (answer) => {
  const text = answer.body.toString();
  try { return { status: answer.status, body: text ? JSON.parse(text) : null }; } catch { return { status: answer.status, body: text }; }
};
const shape = ({ status, body }) => ({ status, keys: body && typeof body === "object" ? Object.keys(body).sort() : body });

test("a phone reads usage and insights and sets usage caps as pinned Node lets it; the CSV and the caps' read stay closed", {
  skip, timeout: 240_000,
}, async (t) => {
  const results = {};
  for (const topology of TOPOLOGIES) {
    const r = await rig(t, topology, { reply: "Unused reply.", cadence: "8:100" });
    const dir = join(dirname(r.companionDir), "workspace");
    const [phone] = r.devices;
    const session = await r.connect(phone.token);
    const ask = async (method, path, body) => parsed(await http(session, method, path, {
      token: phone.token, ...(body === undefined ? {} : { headers: JSON_HEADERS, body: JSON.stringify(body) }),
    }));
    const usage = await ask("GET", `/api/usage?${RANGE}`);
    const badRange = await ask("GET", "/api/usage?from=nope&to=2026-01-31");
    const insights = await ask("GET", `/api/usage/insights?${RANGE}&tz=UTC`);
    const badZone = await ask("GET", `/api/usage/insights?${RANGE}&tz=Not/AZone`);
    const csv = await ask("GET", `/api/usage.csv?${RANGE}`);
    const capsRead = await ask("GET", "/api/usage/caps");
    const capsBad = await ask("PUT", "/api/usage/caps", { stops: "sometimes" });
    const capsUnknownBot = await ask("PUT", "/api/usage/caps", { ...CAPS, bots: { "no-such-bot": { usd: 1 } } });
    const capsSet = await ask("PUT", "/api/usage/caps", CAPS);
    const saved = JSON.parse(await readFile(join(dir, "config.json"), "utf8")).usageCaps ?? null;
    const desktopUsage = await call(r.api, "GET", `/api/usage?${RANGE}`);
    session.shutdown();
    results[topology] = {
      usage: shape(usage), usageCaps: usage.body?.caps ? Object.keys(usage.body.caps).sort() : null, badRange, insights: shape(insights), badZone,
      csv: csv.status, capsRead: capsRead.status, capsBad: capsBad.status, capsUnknownBot, capsSet: shape(capsSet), saved,
      desktopUsage: shape(desktopUsage),
    };
    t.diagnostic(JSON.stringify({ topology, ...results[topology] }));
  }
  assert.equal(results.T1.usage.status, 200);
  assert.equal(results.T1.capsSet.status, 200);
  assert.deepEqual(results.T1.saved, { stops: "everything", server: { usd: 5 }, bots: {} });
  for (const topology of ["T2", "T3"]) assert.deepEqual(results[topology], results.T1, topology);
});

test("an announcement read by a phone is what the desktop reads", { skip, timeout: 240_000 }, async (t) => {
  const results = {};
  for (const topology of TOPOLOGIES) {
    const r = await rig(t, topology, { reply: "Unused reply.", cadence: "8:100" });
    const [phone] = r.devices;
    const session = await r.connect(phone.token);
    const read = parsed(await http(session, "GET", "/api/announcements", { token: phone.token }));
    const post = parsed(await http(session, "POST", "/api/announcements", { token: phone.token, headers: JSON_HEADERS, body: "{}" }));
    const desktop = await call(r.api, "GET", "/api/announcements");
    session.shutdown();
    results[topology] = { read, post: post.status, desktop };
    t.diagnostic(JSON.stringify({ topology, ...results[topology] }));
  }
  assert.equal(results.T1.read.status, 200);
  assert.deepEqual(results.T1.read, results.T1.desktop);
  for (const topology of ["T2", "T3"]) {
    assert.deepEqual(results[topology].read, results[topology].desktop, `${topology} phone and desktop`);
    assert.equal(results[topology].read.status, 200, topology);
    assert.equal(results[topology].post, results.T1.post, `${topology} other method`);
    if (results.T1.read.body?.disabled) assert.deepEqual(results[topology].read, results.T1.read, topology);
  }
});
