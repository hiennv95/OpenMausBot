// A bot's running turn hands work to a teammate over MCP: the teammate's turn runs in the pair's standing work thread and
// its result wakes the asker with a new turn. The two servers are driven the same way and compared on the tool's answer,
// the runtime record, every conversation the hand-off touched, the frames a phone hears and the prompt each engine run got.
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { writeFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { openSse } from "../../../../server/testing/sse.ts";
import { startPlace, request, waitFor } from "./handoff-run-rig.mjs";
import { ASK, BRIEF, TIME, UUID, engineArgs, handoffCalls, maskPrompt, observe, settled, toolAnswer, turnWords } from "./coordinate-rig.mjs";

const SCRATCH = process.env.OMB_SCRATCH ?? "";

async function runHandoff(t, kind, format, { options = {}, text = ASK } = {}) {
  const place = await startPlace(kind, format, { names: ["walk", "cloud"], calls: handoffCalls(text, options.input), capture: true, ...options, env: { FAKE_CLAUDE_HOOKS: "1", ...options.env } });
  t.after(() => place.close());
  const heard = await openSse(`${place.url}/api/events?frames=thread`, { ...place.desk, "sec-fetch-site": "same-origin" });
  await heard.until((frame) => frame.kind === "hello");
  const sent = await request(place.url, `/api/bots/${place.bot("walk")}/messages`, { method: "POST", headers: { "content-type": "application/json", ...place.desk }, body: JSON.stringify({ threadId: place.seeded.threads.walk, text, sendId: randomUUID() }) });
  assert.equal(sent.status, 202);
  await settled(place);
  await waitFor(async () => (await request(place.url, `/api/threads/${place.seeded.threads.walk}/messages?limit=80`, { headers: place.desk })).body.messages.filter((row) => row.kind === "digest").length >= 2, 60_000);
  const seen = await observe(place, heard);
  heard.close();
  if (place.rust) assert.equal(Buffer.concat(place.rust.err).toString(), "", "the server reported a problem");
  return { place, seen };
}

for (const format of [2, 3]) {
  test(`a hand-off between two bots runs and wakes the asker as pinned Node does, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const [node, rust] = await Promise.all([runHandoff(t, "node", format), runHandoff(t, "rust", format)]);
    if (SCRATCH) await writeFile(join(SCRATCH, `handoff-${format}.json`), JSON.stringify({ node: node.seen, rust: rust.seen }, null, 1));
    const [expected, actual] = [node.seen, rust.seen];
    assert.deepEqual(actual.runtime, expected.runtime);
    assert.deepEqual(actual.messages, expected.messages);
    assert.deepEqual(actual.tasks, expected.tasks);
    assert.equal(actual.prompts.length, 3);
    assert.equal(expected.prompts.length, 3);
    for (const index of [0, 1, 2]) assert.equal(turnWords(maskPrompt(actual.prompts[index], "rust")), turnWords(maskPrompt(expected.prompts[index], "node")), `prompt ${index}`);
    // Pinned Node patches a reply as terminal before it patches it as succeeded, its person row as no longer pending, and
    // the tool call's row with its result; Rust patches the reply once and has no result to patch.
    const early = (frame) => frame.kind === "message.patch" && frame.message?.turnTerminal === true && frame.message?.turnSucceeded === undefined;
    const unpended = (frame) => frame.kind === "message.patch" && frame.message?.role === "user";
    const called = (frame) => frame.message?.tool?.name === "coordinate_bots";
    const shape = (frames) => frames.filter((frame) => !early(frame) && !unpended(frame) && !called(frame)).map((frame) => `${frame.threadId ?? ""} ${frame.kind} ${frame.message?.kind ?? ""}`).sort();
    assert.deepEqual(shape(actual.frames), shape(expected.frames));
    assert.equal(expected.frames.filter(early).length, 3);
    assert.equal(actual.frames.filter(early).length, 0);
  });
}


for (const format of [2, 3]) {
  test(`the tools answer a hand-off and its status as pinned Node does, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const answered = {};
    for (const kind of ["node", "rust"]) {
      const place = await startPlace(kind, format, { names: ["walk", "cloud"], startHold: "turns", capture: true });
      t.after(() => place.close());
      const sent = await request(place.url, `/api/bots/${place.bot("walk")}/messages`, { method: "POST", headers: { "content-type": "application/json", ...place.desk }, body: JSON.stringify({ threadId: place.seeded.threads.walk, text: ASK, sendId: randomUUID() }) });
      assert.equal(sent.status, 202);
      const first = await engineArgs(place, 1);
      const input = { bot_ids: [place.bot("cloud")], message: BRIEF };
      const out = { empty: await toolAnswer(first, "assignment_status", {}), unknown: await toolAnswer(first, "assignment_status", { id: "no-such-assignment" }) };
      out.first = await toolAnswer(first, "coordinate_bots", input);
      out.again = await toolAnswer(first, "coordinate_bots", input);
      const child = JSON.parse(out.first.content[0].text).receipts[0].requestId;
      out.sameTurn = await toolAnswer(first, "assignment_status", { id: child });
      out.badId = await toolAnswer(first, "assignment_status", { id: "x" });
      out.badWait = await toolAnswer(first, "assignment_status", { wait_ms: -1 });
      await settled(place, () => place.letStart());
      const bots = (await request(place.url, "/api/bots?messages=0", { headers: place.desk })).body.bots;
      const work = bots.find((bot) => bot.id === place.bot("cloud")).tasks.find((task) => task.openedBy?.kind === "work");
      const names = new Map([[place.bot("walk"), "bot:walk"], [place.bot("cloud"), "bot:cloud"], [work?.threadId, "thread:work"], [child, "<child>"]]);
      answered[kind] = JSON.parse(JSON.stringify(out).replace(UUID, (id) => names.get(id) ?? "<id>").replace(TIME, "<time>"));
    }
    const [theirs, ours] = [answered.node, answered.rust];
    assert.deepEqual(ours.first, theirs.first);
    assert.equal(JSON.parse(theirs.first.content[0].text).receipts[0].outcome, "queued");
    for (const key of ["empty", "sameTurn", "badId", "badWait", "unknown"]) assert.deepEqual(ours[key], theirs[key], key);
    assert.match(theirs.sameTurn.content[0].text, /was handed out during this turn/u);
    assert.equal(theirs.empty.content[0].text, "Nothing outstanding: no assignment of this conversation is still open.");
    assert.match(theirs.unknown.content[0].text, /^No assignment no-such-assignment is known here/u);
    // Pinned Node starts the teammate's turn while the asker's still runs, so its second send meets work under way; Rust starts it once the asker's turn ends.
    const second = (side) => JSON.parse(answered[side].again.content[0].text);
    assert.deepEqual([second("node").receipts[0].outcome, second("node").receipts[0].detail], ["injected", "already sent: it is under way and its result will resume you"]);
    assert.deepEqual([second("rust").receipts[0].outcome, second("rust").receipts[0].detail], ["queued", "already sent: it is queued and its result will resume you"]);
    const { outcome: _a, detail: _b, ...before } = second("node").receipts[0];
    const { outcome: _c, detail: _d, ...after } = second("rust").receipts[0];
    assert.deepEqual(after, before);
    assert.equal(second("rust").message, second("node").message);
  });
}
