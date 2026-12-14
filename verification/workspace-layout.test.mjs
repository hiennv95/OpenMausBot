import assert from "node:assert/strict";
import { copyFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { test } from "node:test";
import { waitFor } from "../companion/test/e2e/wait.ts";
import { waitForExit } from "../server/testing/cleanup.ts";
import { importUpstream, launchVerificationServer } from "./upstream-source.mjs";

const { folderState } = await importUpstream("server/registry-state.ts");
const marker = (directory) => JSON.parse(readFileSync(join(directory, "data-format.json"), "utf8")).format;

async function conversation({ info }) {
  const response = await fetch(`${info.url}/api/bots?messages=200&tail=20`, { signal: AbortSignal.timeout(5_000) });
  assert.equal(response.status, 200);
  const { bots } = await response.json();
  assert.equal(bots.length, 1);
  const [{ id, threadId, tasks }] = bots;
  return { id, threadId, tasks: tasks.map((task) => task.threadId) };
}

async function launch(t, { source, starter, rowsOff = false } = {}) {
  const server = await launchVerificationServer({}, undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (_, directory) => {
    if (source) {
      for (const name of ["bots.json", "data-format.json", "environment-id", "messages.db", "registry.db"]) {
        const file = join(source, name);
        if (name !== "registry.db" || existsSync(file)) copyFileSync(file, join(directory, name));
      }
    }
    if (rowsOff) {
      const file = join(directory, "providers", "announcements", "thread-rows.json");
      mkdirSync(dirname(file), { recursive: true });
      writeFileSync(file, JSON.stringify({ feed: { updatedAt: "2100-01-01T00:00:00Z", rowsOff: ["*"] } }));
    }
  }, starter ? { starter, members: [starter] } : undefined);
  t.after(() => server.close());
  return server;
}

async function stop({ child }) {
  await waitForExit(child, { signal: "SIGTERM" });
  assert.equal(child.exitCode, 0);
}

test("pinned Node reads the same format-2 conversation before SQLite and with conflicting shadow rows", { timeout: 60_000 }, async (t) => {
  const first = await launch(t, { rowsOff: true });
  const original = await conversation(first);
  assert.deepEqual(original.tasks, [original.threadId]);
  assert.equal(marker(first.info.dataDir), 2);
  await stop(first);
  assert.equal(folderState(first.info.dataDir).db.kind, "missing");

  const withShadow = await launch(t, { source: first.info.dataDir, starter: original.id });
  const directory = withShadow.info.dataDir;
  await waitFor(() => folderState(directory).db.layout === "json", 15_000);
  assert.deepEqual(await conversation(withShadow), original);
  await stop(withShadow);
  const shadow = folderState(directory);
  assert.equal(shadow.flipped, false);
  assert.deepEqual(shadow.db, { kind: "ok", version: 2, layout: "json" });

  const db = new DatabaseSync(join(directory, "registry.db"));
  try {
    db.prepare("INSERT INTO threads(thread_id, owner_kind, owner_id, seq, record) VALUES (?, 'bot', ?, 9999, ?)")
      .run("shadow-only", original.id, JSON.stringify({ threadId: "shadow-only", title: "Shadow-only stale row" }));
  } finally {
    db.close();
  }

  const restarted = await launch(t, { source: directory, starter: original.id, rowsOff: true });
  assert.equal(marker(restarted.info.dataDir), 2);
  assert.deepEqual(await conversation(restarted), original);
  const restartedShadow = new DatabaseSync(join(restarted.info.dataDir, "registry.db"), { readOnly: true });
  try {
    assert.ok(restartedShadow.prepare("SELECT 1 FROM threads WHERE thread_id = 'shadow-only'").get());
  } finally {
    restartedShadow.close();
  }
});
