import assert from "node:assert/strict";
import { test } from "node:test";
import { SERVERS, callers, same } from "./cloud-send-callers.mjs";

// The Team Cloud's board and conversation sharing: a desktop server answers them as an unknown route or as the share
// route's plain not found, to each caller the same as pinned Node.
const BOARD = [
  ["GET", "/api/board"], ["GET", "/api/board?groupId=g"], ["GET", "/api/board/"], ["GET", "/api/board/people?groupId=g"],
  ["POST", "/api/board/items", '{"groupId":"g","title":"t","text":"x"}'], ["POST", "/api/board/items", "not json"],
  ["PATCH", "/api/board/items/t-1", '{"move":"cancel"}'], ["DELETE", "/api/board/items/t-1"], ["PATCH", "/api/board/items/t%201", "{}"],
  ["PUT", "/api/board"], ["POST", "/api/board"], ["DELETE", "/api/board"], ["PUT", "/api/board/items"], ["GET", "/api/board/items"],
  ["GET", "/api/board/items/t-1"], ["POST", "/api/board/items/t-1", "{}"], ["GET", "/api/board/people"], ["POST", "/api/board/people", "{}"],
  ["GET", "/api/board/x/y/z"],
];
const SHARE = [
  ["GET", "/api/bots/x/tasks/y/share"], ["POST", "/api/bots/x/tasks/y/share", '{"with":"team"}'], ["POST", "/api/bots/x/tasks/y/share", '{"with":{"email":"a@example.test"}}'],
  ["POST", "/api/bots/x/tasks/y/share", "not json"], ["PUT", "/api/bots/x/tasks/y/share", "{}"], ["DELETE", "/api/bots/x/tasks/y/share"], ["PATCH", "/api/bots/x/tasks/y/share", "{}"],
  ["GET", `/api/bots/${"a".repeat(129)}/tasks/y/share`],
  ["GET", `/api/bots/${"a".repeat(128)}/tasks/${"b".repeat(128)}/share`], ["GET", "/api/bots/x.y/tasks/y/share"], ["GET", "/api/bots/x/tasks/y%20z/share"],
  ["GET", "/api/bots/x/memory/team"], ["POST", "/api/bots/x/memory/team", "{}"], ["DELETE", "/api/bots/x/memory/team/e-1"], ["PUT", "/api/bots/x/memory/team"],
];

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`team-only routes, format ${format}, ${server}`, { timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: ["one", "two"], config });
    let compared = 0;
    for (const caller of found.who) {
      for (const [method, path, body] of [...BOARD, ...SHARE]) {
        await same(found, caller, method, path, body);
        compared++;
      }
    }
    assert.equal(compared, found.who.length * (BOARD.length + SHARE.length));
  });
}
