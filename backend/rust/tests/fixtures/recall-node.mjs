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
  console.log(JSON.stringify({ hits: Object.fromEntries(queries.map((query) => [query, recallMessages(query, threads, 25)])) }));
} finally {
  closeMessageDb();
}
