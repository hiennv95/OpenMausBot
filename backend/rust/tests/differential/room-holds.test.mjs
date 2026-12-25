import assert from "node:assert/strict";
import { once } from "node:events";
import { test } from "node:test";
import { OWNER, SERVERS, callers, dirless, fetchBoth, same, view } from "./cloud-send-callers.mjs";
import { registry } from "./chat-merge-rig.mjs";
import { timeless } from "./bot-move-rest-harness.mjs";

const arrange = `
  const room = store.createGroup("Held room", [bots.one, bots.two, bots.three], false, undefined, { defaultResponder: { kind: "member", botId: bots.two } });
  const kept = store.createGroup("Kept room", [bots.one, bots.two], false);
  store.patchGroup(kept.id, { holds: { [bots.two]: { at: 5, noted: true } } });
  store.createGroup("Direct room", [bots.one, bots.two], true);
`;
const roomNamed = async (found, name) => (await found.ask(found.sides[0], 0, OWNER, "GET", "/api/bots?messages=0")).body.groups.find((group) => group.name === name).id;
const post = (room, body) => ["POST", `/api/groups/${room}/holds`, typeof body === "string" ? body : JSON.stringify(body)];

/** What a hold makes: its clock reading is each server's own. */
const settled = (side, answer) => timeless(view(side, answer));
const stored = (found, format) => found.sides.map((side) => timeless(dirless(side, registry(side, format))));

for (const format of [2, 3]) {
  test(`room holds, format ${format}`, { timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: ["one", "two", "three"], arrange, config: SERVERS["one owner"] });
    const ids = found.live.ids;
    const room = await roomNamed(found, "Held room");
    const kept = await roomNamed(found, "Kept room");
    const direct = await roomNamed(found, "Direct room");
    const refusals = [
      post(room, "not json"), post(room, "[]"), post(room, "null"), post(room, {}), post(room, { botId: ids.one }), post(room, { held: true }),
      post(room, { botId: ids.one, held: "yes" }), post(room, { botId: ids.one, held: true, extra: 1 }), post(room, { botId: "no way", held: true }), post(room, { botId: 7, held: true }),
      post("no-such-room", { botId: ids.one, held: true }), post(direct, { botId: ids.one, held: true }), post(room, { botId: "someone-else", held: true }),
      post(kept, { botId: ids.three, held: false }),
      ["POST", `/api/groups/${room}/holds`], ["GET", `/api/groups/${room}/holds`], ["PUT", `/api/groups/${room}/holds`, "{}"], ["DELETE", `/api/groups/${room}/holds`],
    ];
    let compared = 0;
    for (const caller of found.who) {
      for (const [method, path, body] of refusals) {
        await same(found, caller, method, path, body);
        compared++;
      }
    }
    const before = stored(found, format);
    assert.deepEqual(before[1], before[0], "nothing was written by a refusal");

    const steps = [
      ["hold one", room, { botId: ids.one, held: true }, 1], ["hold one again", room, { botId: ids.one, held: true }, 0], ["hold two", room, { botId: ids.two, held: true }, 1],
      ["release one", room, { botId: ids.one, held: false }, 1], ["release one again", room, { botId: ids.one, held: false }, 0],
      ["release a held one", kept, { botId: ids.two, held: false }, 1], ["hold in the kept room", kept, { botId: ids.one, held: true }, 1],
    ];
    const total = steps.reduce((sum, step) => sum + step[3], 0);
    const streams = found.live.live.streams;
    for (const stream of streams) stream.frames.length = 0;
    for (const [label, target, body] of steps) {
      const [theirs, ours] = await fetchBoth(found, OWNER, ...post(target, body));
      assert.deepEqual(settled(found.sides[1], ours), settled(found.sides[0], theirs), label);
      const now = stored(found, format);
      assert.deepEqual(now[1], now[0], `${label}: stored`);
    }
    await Promise.all(streams.map((stream) => {
      let seen = 0;
      return stream.until((frame) => frame.kind === "group" && ++seen >= total, 10_000);
    }));
    const told = streams.map((stream, i) => dirless(found.sides[i], stream.frames.filter((frame) => !["hello", "ping"].includes(frame.kind)).map(({ seq: _seq, ...frame }) => timeless(frame))));
    assert.equal(told[0].length, total, "only a hold that changes something is announced");
    assert.deepEqual(told[1], told[0], "the frames, in order");
    for (const frame of told[0]) assert.equal(frame.kind, "group");

    const hold = await fetchBoth(found, "admin phone", ...post(room, { botId: ids.three, held: true }));
    assert.deepEqual(settled(found.sides[1], hold[1]), settled(found.sides[0], hold[0]), "an admin phone's hold");
    const afterHold = stored(found, format);
    assert.deepEqual(afterHold[1], afterHold[0]);

    const rooms = async () => Promise.all(found.sides.map(async (side, i) => timeless(dirless(side, (await found.ask(side, i, OWNER, "GET", "/api/bots?messages=0")).body.groups))));
    const [theirsRooms, oursRooms] = await rooms();
    assert.deepEqual(oursRooms, theirsRooms, "the rooms as listed");

    const reopen = async (how) => {
      await how();
      found.sides[0] = found.live.live.node;
      found.sides[1] = found.live.live.rust;
    };
    const f = found.live;
    const racing = fetchBoth(found, OWNER, ...post(room, { botId: ids.three, held: false })).catch(() => null);
    await reopen(async () => {
      f.live.rust.child.kill("SIGKILL");
      await once(f.live.rust.child, "exit");
      await racing;
      f.live.rust.lines.close();
      f.live.rust = await f.startRust(f.live.rust.dir);
      await f.watch();
    });
    const killed = (await found.ask(found.sides[1], 1, OWNER, "GET", "/api/bots?messages=0")).body.groups.find((group) => group.id === room);
    assert.ok(["undefined", "object"].includes(typeof killed.holds?.[ids.three]), "the hold is whole or not there");
    assert.deepEqual(Object.keys(killed.holds).filter((id) => id !== ids.three), Object.keys((await found.ask(found.sides[0], 0, OWNER, "GET", "/api/bots?messages=0")).body.groups.find((group) => group.id === room).holds).filter((id) => id !== ids.three));
    const [settledNode, settledRust] = await fetchBoth(found, OWNER, ...post(room, { botId: ids.three, held: false }));
    assert.equal(settledNode.status, 200, settledNode.bytes.toString());
    assert.equal(settledRust.status, 200, `the room is held again, after the kill: ${settledRust.bytes.toString()}`);
    const afterKill = stored(found, format);
    assert.deepEqual(afterKill[1], afterKill[0], "after the kill and the release again");
    const [killedRooms] = await rooms();
    await reopen(() => found.live.reboot());
    const [nodeAgain, rustAgain] = await rooms();
    assert.deepEqual(rustAgain, nodeAgain, "after both start again");
    assert.deepEqual(rustAgain, killedRooms, "what Rust wrote, Rust reads back");
    await reopen(() => found.live.cross());
    const [nodeCrossed, rustCrossed] = await rooms();
    assert.deepEqual(rustCrossed, nodeCrossed, "each opening the other's folder");
    assert.deepEqual(rustCrossed, killedRooms, "and nothing moved");
    const crossedStored = stored(found, format);
    assert.deepEqual(crossedStored[1], crossedStored[0]);
    assert.ok(compared > 0);
  });
}
