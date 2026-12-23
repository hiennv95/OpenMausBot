import assert from "node:assert/strict";
import { realpathSync } from "node:fs";
import { DATA_DIR } from "../../../../server/config.ts";
import { closeMessageDb, prepared, recallMessages } from "../../../../server/message-db.ts";

// What pinned Node's recall reads from a copy of a workspace's messages.db, and whether its FTS index is still whole.
const [directory, encoded] = process.argv.slice(2);
assert.equal(realpathSync(DATA_DIR), realpathSync(directory));
const { threads, queries } = JSON.parse(encoded);
try {
  prepared("INSERT INTO messages_fts(messages_fts) VALUES('integrity-check')").run();
  const holding = (query) => prepared(`SELECT id FROM messages WHERE kind IN ('text', 'digest') AND thread_id IN (${threads.map(() => "?").join(", ")}) AND instr(lower(text), lower(?)) > 0`)
    .all(...threads, query).map((row) => row.id);
  console.log(JSON.stringify({
    hits: Object.fromEntries(queries.map((query) => [query, recallMessages(query, threads, 25)])),
    expected: Object.fromEntries(queries.map((query) => [query, holding(query)])),
  }));
} finally {
  closeMessageDb();
}
