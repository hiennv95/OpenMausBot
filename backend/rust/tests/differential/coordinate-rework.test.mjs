// A bot sends a teammate the same request again with rework=true after the first one ended (done, failed, or stopped by the
// person). Played on pinned Node and on Rust on data formats 2 and 3 and compared on the record, every conversation, the
// tasks and the prompts.
import assert from "node:assert/strict";
import { HOLD, prompted, quiet, workThread } from "./coordinate-edge-rig.mjs";
import { ASK, both, send } from "./coordinate-many-rig.mjs";
import { test } from "node:test";

const AGAIN = "Do it again, via cloud.";
const JOB = "Count this week's orders.";

const rows = (s) => s.rows().map((row) => [row.status, row.outcome]);
const calls = (extra) => (seeded) => ({
  [`).\n\n${ASK}`]: [send("cloud", JOB)(seeded)],
  [`).\n\n${AGAIN}`]: [send("cloud", JOB, { rework: true })(seeded)],
  ...extra,
});

for (const format of [2, 3]) {
  test(`rework after a finished request runs it again, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { node } = await both(t, format, "rework-done", {
      names: ["walk", "cloud"], rows: 4, calls: () => calls({}),
      drive: async (s) => {
        await s.send("walk", ASK);
        await quiet(s, 2);
        await s.send("walk", AGAIN);
      },
    });
    assert.deepEqual(rows(node.s), [["completed", "done"], ["completed", "done"], ["completed", "done"], ["completed", "done"]]);
  });

  test(`rework after a failed request retries it, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { node } = await both(t, format, "rework-failed", {
      names: ["walk", "cloud"], rows: 4, failure: "bot:cloud", calls: () => calls({}),
      drive: async (s) => {
        await s.send("walk", ASK);
        await quiet(s, 2);
        await s.send("walk", AGAIN);
      },
    });
    assert.deepEqual(rows(node.s).map(([status]) => status), ["completed", "failed", "completed", "completed"]);
  });

  test(`rework after the person stopped the teammate runs it again, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { node } = await both(t, format, "rework-stopped", {
      names: ["walk", "cloud"], rows: 4, calls: () => calls({ "Brief from @walk": [HOLD] }),
      drive: async (s) => {
        await s.send("walk", ASK);
        await s.until(() => s.rows().length === 2 && s.rows()[1].status === "running");
        await prompted(s, "Brief from @walk");
        assert.equal((await s.stop("cloud", await workThread(s))).status, 200);
        await quiet(s, 2);
        await s.place.releaseCalls();
        await s.send("walk", AGAIN);
      },
    });
    assert.deepEqual(rows(node.s).map(([status]) => status), ["completed", "cancelled", "completed", "completed"]);
  });
}
