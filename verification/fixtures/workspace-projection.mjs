import assert from "node:assert/strict";
import { copyFileSync, existsSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { waitForExit } from "../../server/testing/cleanup.ts";
import { openSse } from "../../server/testing/sse.ts";
import { launchVerificationServer } from "../upstream-source.mjs";

const target = process.argv[2];
const fixture = await launchVerificationServer();
try {
  const response = await fetch(`${fixture.info.url}/api/bots?messages=50`, { signal: AbortSignal.timeout(5000) });
  assert.equal(response.status, 200);
  const { cursor, ...snapshot } = await response.json();
  assert.equal(typeof cursor, "string");
  assert.equal(snapshot.bots.length, 1);
  assert.equal(snapshot.bots[0].approvalMode, "full");
  assert.ok(snapshot.bots[0].messages.some((message) => message.helperIntro));
  const history = await fetch(`${fixture.info.url}/api/threads/${snapshot.bots[0].threadId}/messages`, { signal: AbortSignal.timeout(5000) });
  assert.equal(history.status, 200);
  const thread = await history.json();
  const events = [];
  for (const since of [cursor, "stale:0"]) {
    const stream = await openSse(`${fixture.info.url}/api/events?window=1&frames=thread&since=${encodeURIComponent(since)}`);
    try {
      const { cursor: eventCursor, ...hello } = await stream.until((frame) => frame.kind === "hello", 5000);
      assert.equal(typeof eventCursor, "string");
      events.push(hello);
    } finally {
      stream.close();
    }
  }

  await waitForExit(fixture.child, { signal: "SIGTERM" });
  assert.equal(fixture.child.exitCode, 0);
  for (const name of ["data-format.json", "bots.json", "messages.db", "messages.db-wal", "registry.db", "registry.db-wal"]) {
    const source = join(fixture.info.dataDir, name);
    if (existsSync(source)) copyFileSync(source, join(target, name));
  }
  writeFileSync(join(target, "expected.json"), JSON.stringify({ snapshot, thread, events }));
} finally {
  await fixture.close();
}
