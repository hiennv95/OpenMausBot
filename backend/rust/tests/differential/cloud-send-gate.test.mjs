import assert from "node:assert/strict";
import { test } from "node:test";
import { SERVERS, callers, dirless } from "./cloud-send-callers.mjs";

const SERVED = [
  ["GET", "/api/cloud-send/chats"], ["GET", "/api/cloud-send/chats/ids?thread=x"], ["GET", "/api/cloud-send/chats/rows?thread=x"],
  ["GET", "/api/cloud-send/chats/attachment/x"], ["GET", "/api/cloud-send/files"], ["GET", "/api/cloud-send/files?path=x&offset=0&length=1"], ["POST", "/api/cloud-send/chats/verify", "{}"], ["POST", "/api/cloud-send/chats/attachments", "{}"],
  ["GET", "/api/move/freeze"], ["POST", "/api/move/freeze", '{"cloud":"no"}'], ["DELETE", "/api/move/freeze", "{}"], ["POST", "/api/cloud-send/files"], ["GET", "/api/cloud-send/copied"], ["POST", "/api/cloud-send/copied", "{}"], ["POST", "/api/cloud-send/chats", "{}"],
];
const NOT_SERVED = [
  ["GET", "/api/cloud-send"], ["GET", "/api/cloud-send?item=bot:x"], ["GET", "/api/cloud-send/changes?bots=x"], ["GET", "/api/cloud-send/manifest"],
  ["POST", "/api/cloud-send/chats/settings", "{}"], ["POST", "/api/cloud-send/chats/owner", "{}"],
  ["GET", "/api/cloud-send/kind?key=x"], ["PUT", "/api/cloud-send/kind", "{}"],
  ["DELETE", "/api/cloud-send/kind?key=x"], ["GET", "/api/cloud-send/memory"], ["POST", "/api/cloud-send/memory", "{}"],
  ["POST", "/api/cloud-send/scope", "{}"], ["POST", "/api/cloud-send/home", "{}"], ["POST", "/api/cloud-send/lease", "{}"],
  ["POST", "/api/cloud-send/arrived", "{}"], ["POST", "/api/cloud-send/automations-off", "{}"], ["POST", "/api/cloud-send/verify-secrets", "{}"],
  ["GET", "/api/cloud-send/nothing"], ["GET", "/api/cloud-send/chats?scope=gone"], ["PUT", "/api/move/freeze", "{}"], ["PATCH", "/api/move/freeze", "{}"],
];
const refusal = ({ status, body }) => [401, 403, 405, 409].includes(status)
  || (status === 404 && typeof body?.error === "string" && (body.error === "not found" || body.error.startsWith("no route")));

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`cloud-send gate, format ${format}, ${server}`, { timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: ["one"], config });
    const { node, rust } = found.live.live;
    assert.equal(found.who.includes("bot-link sign-in"), server === "one owner");
    let refused = 0;
    let answered = 0;
    let waiting = 0;
    for (const caller of found.who) {
      for (const [method, path, body] of [...SERVED, ...NOT_SERVED]) {
        const [theirs, ours] = await found.both(caller, method, path, body);
        const label = `${caller} ${method} ${path}`;
        if (refusal(theirs)) {
          assert.deepEqual(ours, theirs, label);
          refused++;
        } else if (SERVED.some(([m, p]) => m === method && p === path)) {
          // The disk's free space moves between two reads; the files tests check it.
          const unspaced = (answer) => (answer.body?.space ? { ...answer, body: { ...answer.body, space: "disk" } } : answer);
          assert.deepEqual(dirless(rust, unspaced(ours)), dirless(node, unspaced(theirs)), label);
          answered++;
        } else {
          assert.equal(ours.status, 501, label);
          assert.match(ours.body?.error ?? "", /not available on this server yet/, label);
          waiting++;
        }
      }
    }
    assert.ok(refused > 0 && answered > 0 && waiting > 0, `${refused} refused, ${answered} answered, ${waiting} not served`);
  });
}
