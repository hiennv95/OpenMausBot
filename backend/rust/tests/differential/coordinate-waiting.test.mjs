// A hand-off that has to wait, one sent one way, and a work thread that closed while unread, each on pinned Node and on
// Rust on data formats 2 and 3: the note the asker's conversation gets after half a minute, what a notice writes and what
// a failed one says, and the archive once the person has read the thread.
import assert from "node:assert/strict";
import { test } from "node:test";
import { HOLD, hand, script, workThread } from "./coordinate-edge-rig.mjs";
import { ASK, both, request, send } from "./coordinate-many-rig.mjs";

const AGAIN = "Ask cloud to count the returns";
const json = (place) => ({ "content-type": "application/json", ...place.desk });

for (const format of [2, 3]) {
  test(`a hand-off behind an earlier turn says so after half a minute, on format ${format}`, { timeout: 600_000 }, async (t) => {
    await both(t, format, "waiting-note", {
      names: ["walk", "cloud"], rows: 4, apart: (seeded) => seeded.bots.cloud,
      calls: script({
        asker: [hand("cloud")], helper: [HOLD],
        also: (seeded) => ({ [`).\n\n${AGAIN}`]: [send("cloud", "Count this week's returns.")(seeded)] }),
      }),
      drive: async (s) => {
        await s.send("walk", ASK);
        await s.until(async () => s.rows().length === 2 && s.rows()[1].status === "running");
        await s.send("walk", AGAIN);
        await s.until(async () => (await s.messages(s.thread("walk"))).some((row) => /hasn't started this yet/u.test(row.text ?? row.tool?.name ?? "")), 90_000);
        await s.place.releaseApart();
      },
    }, { inboxAsSet: true, wakesMasked: true });
  });

  test(`a hand-off sent one way brings nothing back, on format ${format}`, { timeout: 300_000 }, async (t) => {
    await both(t, format, "notice", {
      names: ["walk", "cloud"], rows: 2, calls: script({ asker: [hand("cloud", { reply: "none" })] }),
      drive: async (s) => { await s.send("walk", ASK); },
    });
  });

  test(`a one-way hand-off the person stops is told to the sender, on format ${format}`, { timeout: 300_000 }, async (t) => {
    await both(t, format, "notice-stopped", {
      names: ["walk", "cloud"], rows: 2, apart: (seeded) => seeded.bots.cloud,
      calls: script({ asker: [hand("cloud", { reply: "none" })], helper: [HOLD] }),
      drive: async (s) => {
        await s.send("walk", ASK);
        await s.until(async () => s.rows().length === 2 && s.rows()[1].status === "running");
        await s.stop("cloud", await workThread(s));
      },
    });
  });

  test(`a notice can be answered with a notice back into the thread it came from, on format ${format}`, { timeout: 300_000 }, async (t) => {
    await both(t, format, "notice-back", {
      names: ["walk", "cloud"], rows: 3,
      calls: (seeded) => script({
        asker: [hand("cloud", { reply: "none" })],
        helper: [send("walk", "Counted 42 orders.", { reply: "none", thread: seeded.threads.walk })],
      })(seeded),
      drive: async (s) => { await s.send("walk", ASK); },
    });
  });

  test(`a work thread closed while unread is archived once the person reads it, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { node, rust } = await both(t, format, "closes-at", {
      names: ["walk", "cloud"], rows: 2, calls: script({ asker: [hand("cloud")] }),
      drive: async (s) => {
        await s.send("walk", ASK);
        await s.until(async () => s.rows().length === 2 && s.rows()[1].status === "completed");
        const thread = await workThread(s);
        const task = async () => (await request(s.place.url, "/api/bots?messages=0", { headers: s.place.desk })).body.bots
          .find((bot) => bot.id === s.place.bot("cloud")).tasks.find((one) => one.threadId === thread);
        await s.until(async () => (await task()).openedBy?.closesAt !== undefined);
        assert.equal((await task()).archivedAt, undefined, "an unread thread stays");
        const read = await request(s.place.url, `/api/bots/${s.place.bot("cloud")}/read`, { method: "POST", headers: json(s.place), body: JSON.stringify({ threadId: thread }) });
        assert.ok(read.status < 300, JSON.stringify(read.body));
        await s.until(async () => (await task()).archivedAt !== undefined);
      },
    });
    assert.ok(node && rust);
  });
}
