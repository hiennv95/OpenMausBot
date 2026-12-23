// A send never writes into a conversation whose turn is running: it waits, as in pinned Node.
import assert from "node:assert/strict";
import { test } from "node:test";
import { jsonHeaders, request, startPlace } from "./handoff-run-rig.mjs";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

const CHATS = "/api/cloud-send/chats";

for (const format of [2, 3]) {
  test(`rows sent to a conversation that is working wait until it is done, on format ${format}`, { timeout: 120_000 }, async (t) => {
    const places = await Promise.all([startPlace("node", format, { hold: true }), startPlace("rust", format, { hold: true })]);
    t.after(() => Promise.all(places.map((place) => place.close())));
    const seen = [];
    for (const place of places) {
      const bot = place.bot("walk");
      const get = async (path) => (await request(place.url, path, { headers: place.desk })).body;
      const heads = async () => (await get(CHATS)).conversations.filter((head) => head.bot === bot);
      const thread = (await get("/api/bots?messages=0")).bots.find((one) => one.id === bot).threadId;
      const { dataDir } = await get(CHATS);
      const post = (path, body) => request(place.url, path, { method: "POST", headers: jsonHeaders(place.desk), body: JSON.stringify(body) });
      const sent = await post(`/api/bots/${bot}/messages`, { text: "Count the orders" });
      assert.ok(sent.status < 300, JSON.stringify(sent));
      const busy = async () => (await heads()).find((head) => head.threadId === thread)?.busy;
      const until = (state) => waitFor(async () => await busy() === state, 30_000);
      await until(true);
      const body = { v: 1, dataDir, conversations: [{ bot, threadId: thread, task: null, rows: [{ id: "sent-1", at: 1000, role: "bot", kind: "text", text: "from there" }], leaf: "sent-1", sent: true }] };
      const during = await post(CHATS, body);
      const held = (await get(`/api/threads/${thread}/messages?limit=50`)).messages.some((row) => row.id === "sent-1");
      await place.release();
      await until(false);
      const after = await post(CHATS, body);
      const kept = (await get(`/api/threads/${thread}/messages?limit=50`)).messages.some((row) => row.id === "sent-1");
      const named = ({ status, body: answer }) => ({ status, answer: JSON.parse(JSON.stringify(answer).replaceAll(thread, "<thread>")) });
      seen.push({ during: named(during), held, after: named(after), kept });
    }
    assert.deepEqual(seen[0].during.answer.waiting, ["<thread>"]);
    assert.deepEqual(seen[1], seen[0]);
  });
}
