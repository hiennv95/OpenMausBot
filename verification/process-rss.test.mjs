import assert from "node:assert/strict";
import { test } from "node:test";
import { treeRss } from "../backend/rust/benchmarks/process-rss.mjs";

test("RSS sums visible components from one snapshot without double-counting nested roots", () => {
  const rows = [[3, 1, 100], [4, 3, 50], [5, 1, 180], [6, 5, 20], [7, 1, 8_000]];
  assert.deepEqual(treeRss(rows, [3, 5]), { bytes: 350 * 1024, processes: 4 });
  assert.deepEqual(treeRss(rows, [3, 5, 6]), { bytes: 350 * 1024, processes: 4 });
  assert.equal(treeRss(rows, [3, 8]), null);
  const later = rows.map(([pid, parent, rss]) => [pid, parent, pid === 3 ? 40 : pid === 5 ? 220 : rss]);
  assert.equal(Math.max(treeRss(rows, [3, 5]).bytes, treeRss(later, [3, 5]).bytes), 350 * 1024);
});
