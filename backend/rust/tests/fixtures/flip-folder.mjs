import assert from "node:assert/strict";
import { existsSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { DATA_DIR } from "../../../../server/config.ts";
import { stampDataFormat } from "../../../../server/data-format.ts";
import { acquireDataDirLease } from "../../../../server/data-dir-lease.ts";
import { handFlip } from "../../../../server/testing/flipped-folder.ts";

const [directory] = process.argv.slice(2);
assert.equal(realpathSync(DATA_DIR), realpathSync(directory));
const lease = acquireDataDirLease(DATA_DIR);
try {
  if (!existsSync(join(directory, "groups.json"))) writeFileSync(join(directory, "groups.json"), "[]");
  handFlip(directory);
  stampDataFormat(directory, "fixture", { reads: 3, writes: 3 });
} finally {
  lease.release();
}
