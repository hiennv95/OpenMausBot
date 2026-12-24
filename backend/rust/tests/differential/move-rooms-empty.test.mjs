// A room that lists no conversations: pinned Node gives it a first one when it opens the folder; Rust does not start on it.
import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { once } from "node:events";
import { cpSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { DatabaseSync } from "node:sqlite";
import { promisify } from "node:util";
import { MODEL, binary, seedFixture, seedModule } from "./bot-move-rest-harness.mjs";
import { removeTempDir } from "../../../../server/testing/cleanup.ts";

const run = promisify(execFile);
const arrange = `
  const room = store.createGroup("Empty", [bots.one, bots.two]);
  store.appendMessage(room.threadId, { role: "user", kind: "text", text: "  Plan the move\\nsecond line", at: 1_850_000_000_000 });
  store.appendMessage(room.threadId, { role: "bot", kind: "text", text: "answer", at: 1_850_000_000_100 });
  store.patchGroup(room.id, { tasks: [] });
  const quiet = store.createGroup("Quiet", [bots.one]);
  store.patchGroup(quiet.id, { tasks: [] });
`;

const digest = (dir) => {
  const hash = createHash("sha256");
  for (const name of readdirSync(dir).sort()) {
    if (!statSync(join(dir, name)).isFile() || name.endsWith("-wal") || name.endsWith("-shm")) continue;
    hash.update(name).update(readFileSync(join(dir, name)));
  }
  return hash.digest("hex");
};

/** The rooms and their conversations as a folder holds them. */
function held(dir, format) {
  const rooms = JSON.parse(readFileSync(join(dir, "groups.json"), "utf8"));
  if (format === 2) return rooms.map((room) => ({ name: room.name, threadId: room.threadId, tasks: room.tasks ?? null }));
  const db = new DatabaseSync(join(dir, "registry.db"), { readOnly: true });
  try {
    return rooms.map((room) => ({ name: room.name, threadId: room.threadId,
      tasks: db.prepare("SELECT record FROM threads WHERE owner_kind = 'group' AND owner_id = ? ORDER BY seq").all(room.id).map((row) => JSON.parse(row.record)) }));
  } finally { db.close(); }
}

for (const format of [2, 3]) {
  test(`a room that lists no conversation: ${format === 2 ? "pinned Node gives it a first one when it opens the folder" : "pinned Node refuses the folder"}, and Rust refuses to start on it and writes nothing, format ${format}`, { skip: process.platform === "win32", timeout: 300_000 }, async (t) => {
    const root = mkdtempSync(join(tmpdir(), "omb-rooms-empty-"));
    t.after(() => removeTempDir(root));
    const seed = join(root, "seed");
    mkdirSync(seed);
    await seedFixture(seed, format, ["one", "two"], arrange);
    if (format === 3) {
      const db = new DatabaseSync(join(seed, "registry.db"));
      try {
        for (const room of JSON.parse(readFileSync(join(seed, "groups.json"), "utf8")).filter((one) => ["Empty", "Quiet"].includes(one.name))) {
          db.prepare("DELETE FROM threads WHERE owner_kind = 'group' AND owner_id = ?").run(room.id);
        }
      } finally { db.close(); }
    }
    const [nodeDir, rustDir] = [join(root, "node"), join(root, "rust")];
    for (const dir of [nodeDir, rustDir]) cpSync(seed, dir, { recursive: true });
    const before = held(rustDir, format);
    assert.deepEqual(before.filter((room) => ["Empty", "Quiet"].includes(room.name)).map((room) => room.tasks?.length ?? 0), [0, 0], "the fixture holds rooms with no conversation");

    const env = { HOME: nodeDir, OMB_DATA_DIR: nodeDir, OMB_THREAD_ROWS: "off", PATH: process.env.PATH };
    const opening = run(process.execPath, ["--input-type=module", "--eval", seedModule(format, [], "")], { env, timeout: 30_000 });
    let reason;
    if (format === 3) {
      await assert.rejects(opening, (error) => /groups\.json names an open conversation of "(Empty|Quiet)" that the conversation database does not hold/.test(error.stderr));
      reason = /unsupported workspace/;
    } else {
      await opening;
      const rooms = held(nodeDir, format);
      const [empty, quiet] = ["Empty", "Quiet"].map((name) => rooms.find((room) => room.name === name));
      assert.equal(empty.tasks.length, 1);
      assert.deepEqual(Object.keys(empty.tasks[0]), ["threadId", "title", "createdAt", "updatedAt", "lastThreadOrderAt"]);
      assert.equal(empty.tasks[0].threadId, empty.threadId);
      assert.equal(empty.tasks[0].title, "Plan the move", "named from the first line the room's thread holds");
      assert.equal(empty.tasks[0].updatedAt, 1_850_000_000_100, "the time of the newest line the thread holds");
      assert.equal(empty.tasks[0].lastThreadOrderAt, 1_850_000_000_100);
      assert.equal(quiet.tasks[0].updatedAt, quiet.tasks[0].createdAt);
      assert.equal(quiet.tasks[0].title, "New task");
      reason = /a room whose first thread Node titles from its transcript/;
    }

    writeFileSync(join(rustDir, "environment-id"), randomUUID());
    writeFileSync(join(rustDir, "config.json"), JSON.stringify({ defaultModelSelection: MODEL, instances: { claude: { driver: "claudeAgent", config: { cli: join(root, "no-claude"), tools: [] } } } }));
    const unchanged = digest(rustDir);
    const child = spawn(binary, [], { stdio: ["pipe", "pipe", "pipe"], env: { OMB_DATA_DIR: rustDir, OMB_DESKTOP_PARENT: "1" } });
    let said = "";
    child.stderr.on("data", (chunk) => { said += chunk; });
    child.stdout.resume();
    child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: randomUUID() }) + "\n");
    const [code] = await once(child, "exit");
    assert.notEqual(code, 0, "Rust does not start");
    assert.match(said, reason);
    assert.equal(digest(rustDir), unchanged, "nothing written to the folder");
    assert.deepEqual(held(rustDir, format), before);
  });
}
