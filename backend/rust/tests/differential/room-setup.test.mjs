import assert from "node:assert/strict";
import { once } from "node:events";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { OWNER, SERVERS, callers, dirless, fetchBoth, view } from "./cloud-send-callers.mjs";
import { registry } from "./chat-merge-rig.mjs";

const arrange = `
  store.createGroup("Fresh room", [bots.one, bots.two, bots.three], false, undefined, { defaultResponder: { kind: "member", botId: bots.two } });
  store.createGroup("Second fresh", [bots.one, bots.two], false);
  store.createGroup("Third fresh", [bots.one, bots.three], false);
  store.createGroup("Done room", [bots.one, bots.two], false, undefined, { bulletin: "Be brief", defaultResponder: { kind: "everyone" }, completed: true });
  const skipped = store.createGroup("Skipped room", [bots.one, bots.two], false);
  store.patchGroup(skipped.id, { setupSkippedAt: 5 });
  const talked = store.createGroup("Talked room", [bots.one, bots.two], false);
  store.appendMessage(talked.threadId, { role: "user", kind: "text", text: "hello", at: 1000 });
  store.createGroup("Direct room", [bots.one, bots.two], true);
`;
const folder = mkdtempSync(join(tmpdir(), "omb-room-setup-"));
const file = join(folder, "a-file");
writeFileSync(file, "x");
const patch = (room, body) => ["PATCH", `/api/groups/${room}/setup`, typeof body === "string" ? body : JSON.stringify(body)];
const clocks = new Set(["setupCompletedAt", "setupSkippedAt", "createdAt", "updatedAt"]);
const masked = (value) => {
  if (Array.isArray(value)) return value.map(masked);
  if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([key, inner]) => [key, clocks.has(key) && typeof inner === "number" && inner > 1_000_000_000_000 ? "<ms>" : masked(inner)]));
  return value;
};
const seen = (side, answer) => masked(view(side, answer));
const stored = (found, format) => found.sides.map((side) => masked(dirless(side, registry(side, format))));
const roomNamed = async (found, name) => (await found.ask(found.sides[0], 0, OWNER, "GET", "/api/bots?messages=0")).body.groups.find((group) => group.name === name).id;

for (const format of [2, 3]) {
  test(`room setup, format ${format}`, { timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: ["one", "two", "three"], arrange, config: SERVERS["one owner"] });
    const ids = found.live.ids;
    const named = {};
    for (const name of ["Fresh room", "Second fresh", "Third fresh", "Done room", "Skipped room", "Talked room", "Direct room"]) named[name] = await roomNamed(found, name);
    const fresh = named["Fresh room"];
    const complete = (extra = {}) => ({ action: "complete", cwd: folder, bulletin: "Be kind", defaultResponder: { kind: "everyone" }, ...extra });
    const refusals = [
      patch(fresh, "not json"), patch(fresh, "null"), patch(fresh, "[]"), patch(fresh, "7"), patch(fresh, {}), patch(fresh, { action: "stop" }), patch(fresh, { action: 1 }),
      patch("no-such-room", complete()), patch(named["Direct room"], complete()),
      patch(fresh, complete({ cwd: "relative/path" })), patch(fresh, complete({ cwd: join(folder, "missing") })), patch(fresh, complete({ cwd: file })), patch(fresh, complete({ cwd: 7 })),
      patch(fresh, complete({ bulletin: 7 })), patch(fresh, { action: "complete", cwd: folder }), patch(fresh, complete({ bulletin: "x".repeat(12_001) })), patch(fresh, complete({ bulletin: "😀".repeat(6_001) })),
      patch(fresh, complete({ defaultResponder: null })), patch(fresh, complete({ defaultResponder: { kind: "member", botId: "stranger" } })), patch(fresh, complete({ defaultResponder: { kind: "auto", fallbackBotId: "stranger" } })),
      patch(named["Talked room"], complete()), patch(named["Talked room"], { action: "skip" }),
      ["GET", `/api/groups/${fresh}/setup`], ["POST", `/api/groups/${fresh}/setup`, "{}"], ["PUT", `/api/groups/${fresh}/setup`, "{}"], ["DELETE", `/api/groups/${fresh}/setup`],
    ];
    let compared = 0;
    for (const caller of found.who) {
      for (const [method, path, body] of refusals) {
        const [theirs, ours] = await fetchBoth(found, caller, method, path, body);
        assert.deepEqual(seen(found.sides[1], ours), seen(found.sides[0], theirs), `${caller} ${method} ${path} ${body ?? ""}`.slice(0, 200));
        compared++;
      }
    }
    const before = stored(found, format);
    assert.deepEqual(before[1], before[0]);

    const steps = [
      ["complete with folder, note and responder", fresh, complete({ defaultResponder: { kind: "auto", fallbackBotId: ids.three } }), 1],
      ["complete again", fresh, complete({ bulletin: "other" }), 1],
      ["skip a set up room", fresh, { action: "skip" }, 0],
      ["skip", named["Second fresh"], { action: "skip" }, 1],
      ["skip again", named["Second fresh"], { action: "skip" }, 0],
      ["complete after a skip", named["Skipped room"], complete({ cwd: null }), 1],
      ["complete with no folder", named["Third fresh"], { action: "complete", bulletin: "", defaultResponder: { kind: "member", botId: ids.three } }, 1],
      ["complete a set up room again", named["Done room"], complete({ defaultResponder: { kind: "everyone", extra: 1 } }), 1],
    ];
    const total = steps.reduce((sum, step) => sum + step[3], 0);
    const streams = found.live.live.streams;
    for (const stream of streams) stream.frames.length = 0;
    for (const [label, target, body] of steps) {
      const [theirs, ours] = await fetchBoth(found, OWNER, ...patch(target, body));
      assert.deepEqual(seen(found.sides[1], ours), seen(found.sides[0], theirs), label);
      const now = stored(found, format);
      assert.deepEqual(now[1], now[0], `${label}: stored`);
    }
    await Promise.all(streams.map((stream) => {
      let count = 0;
      return stream.until((frame) => frame.kind === "group" && ++count >= total, 10_000);
    }));
    const told = streams.map((stream, i) => dirless(found.sides[i], stream.frames.filter((frame) => !["hello", "ping"].includes(frame.kind)).map(({ seq: _seq, ...frame }) => masked(frame))));
    assert.equal(told[0].length, total, "only a change is announced");
    assert.deepEqual(told[1], told[0], "the frames, in order");

    const rooms = async () => Promise.all(found.sides.map(async (side, i) => masked(dirless(side, (await found.ask(side, i, OWNER, "GET", "/api/bots?messages=0")).body.groups))));
    const [theirsRooms, oursRooms] = await rooms();
    assert.deepEqual(oursRooms, theirsRooms, "the rooms as listed");
    const admin = await fetchBoth(found, "admin phone", ...patch(named["Second fresh"], { action: "skip" }));
    assert.deepEqual(seen(found.sides[1], admin[1]), seen(found.sides[0], admin[0]), "an admin phone's setup");

    const f = found.live;
    const reopen = async (how) => {
      await how();
      found.sides[0] = f.live.node;
      found.sides[1] = f.live.rust;
    };
    const racing = fetchBoth(found, OWNER, ...patch(named["Third fresh"], { action: "skip" })).catch(() => null);
    const raced = fetchBoth(found, OWNER, ...patch(named["Done room"], { action: "skip" })).catch(() => null);
    await reopen(async () => {
      f.live.rust.child.kill("SIGKILL");
      await once(f.live.rust.child, "exit");
      await Promise.all([racing, raced]);
      f.live.rust.lines.close();
      f.live.rust = await f.startRust(f.live.rust.dir);
      await f.watch();
    });
    const afterKill = stored(found, format);
    assert.deepEqual(afterKill[1], afterKill[0], "after the kill");
    const [killedRooms] = await rooms();
    await reopen(() => f.reboot());
    const [nodeAgain, rustAgain] = await rooms();
    assert.deepEqual(rustAgain, nodeAgain, "after both start again");
    assert.deepEqual(rustAgain, killedRooms);
    await reopen(() => f.cross());
    const [nodeCrossed, rustCrossed] = await rooms();
    assert.deepEqual(rustCrossed, nodeCrossed, "each opening the other's folder");
    assert.deepEqual(rustCrossed, killedRooms);
    const crossedStored = stored(found, format);
    assert.deepEqual(crossedStored[1], crossedStored[0]);
    assert.ok(compared > 0);
  });
}
