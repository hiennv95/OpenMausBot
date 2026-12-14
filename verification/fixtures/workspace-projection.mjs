import assert from "node:assert/strict";
import { copyFileSync, existsSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { waitForExit } from "../../server/testing/cleanup.ts";
import { openSse } from "../../server/testing/sse.ts";
import { launchVerificationServer } from "../upstream-source.mjs";

const PERSISTED = ["data-format.json", "bots.json", "messages.db", "messages.db-wal", "registry.db", "registry.db-wal"];

function copyPersisted(source, target) {
  for (const name of PERSISTED) {
    if (existsSync(join(source, name))) copyFileSync(join(source, name), join(target, name));
  }
}

async function capture(url) {
  const response = await fetch(`${url}/api/bots?messages=50`, { signal: AbortSignal.timeout(5000) });
  assert.equal(response.status, 200);
  const { cursor, ...snapshot } = await response.json();
  assert.equal(typeof cursor, "string");
  assert.equal(snapshot.bots.length, 1);
  assert.equal(snapshot.bots[0].approvalMode, "full");
  assert.ok(snapshot.bots[0].messages.some((message) => message.helperIntro));
  const history = await fetch(`${url}/api/threads/${snapshot.bots[0].threadId}/messages`, { signal: AbortSignal.timeout(5000) });
  assert.equal(history.status, 200);
  const thread = await history.json();
  const events = [];
  for (const since of [cursor, "stale:0"]) {
    const stream = await openSse(`${url}/api/events?window=1&frames=thread&since=${encodeURIComponent(since)}`);
    try {
      const { cursor: eventCursor, ...hello } = await stream.until((frame) => frame.kind === "hello", 5000);
      assert.equal(typeof eventCursor, "string");
      events.push(hello);
    } finally {
      stream.close();
    }
  }
  return { snapshot, thread, events };
}

const target = process.argv[2];
const created = await launchVerificationServer();
try {
  await capture(created.info.url);
  await waitForExit(created.child, { signal: "SIGTERM" });
  assert.equal(created.child.exitCode, 0);
  copyPersisted(created.info.dataDir, target);
} finally {
  await created.close();
}

const reopened = await launchVerificationServer(
  {}, undefined, undefined, undefined, undefined, undefined, [], undefined, undefined,
  (_config, dataDir) => copyPersisted(target, dataDir),
);
try {
  writeFileSync(join(target, "expected.json"), JSON.stringify(await capture(reopened.info.url)));
} finally {
  await reopened.close();
}
