// The person stops work in the middle of a hand-off between two bots: the asker's turn, the teammate's, the asker while
// the teammate still works, and a hand-off the same request makes after that. Pinned Node and Rust are driven the same
// way and compared on the record, every conversation the hand-off touched, the tasks, and the prompts the engines got.
import assert from "node:assert/strict";
import { readFile, readdir, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { ASK, BRIEF, HOLD, hand, play, prompted, script, waitFor, workThread } from "./coordinate-edge-rig.mjs";
import { TIME, UUID, maskPrompt, toolAnswer, turnWords } from "./coordinate-rig.mjs";

const SCRATCH = process.env.OMB_SCRATCH ?? "";
/** The teammate's row was stopped before it ever started. */
const unstarted = (seen) => Object.entries(seen.runtime.events).filter(([id]) => id.startsWith("<child")).every(([, events]) => !events.some((event) => event.startsWith("started")));
const sent = (s) => s.messages(s.thread("walk")).then((rows) => rows.some((row) => row.tool?.name?.startsWith("Sent to")));

/** Prompts as each engine received them, in a fixed order, with what the two engines word differently marked. */
const prompts = (seen, side) => seen.prompts.map((prompt) => turnWords(maskPrompt(prompt, side))).sort();

/** Pinned Node starts the teammate at its own next tick, possibly while the asker's turn still ends, and Rust once it ended, so
 * the asker's row is renewed (executions back to 0) before the teammate's start counts on Node when it started first. Returns the count, masked. */
function unrenewed(seen) {
  const row = JSON.parse(seen.runtime.assignments[0]);
  const count = row.json.budgets.executions;
  row.json.budgets.executions = "<masked>";
  seen.runtime.assignments[0] = JSON.stringify(row);
  return count;
}

async function both(t, format, name, spec) {
  const [node, rust] = await Promise.all([play(t, "node", format, spec), play(t, "rust", format, spec)]);
  const masked = spec.startOrder ? { node: unrenewed(node.seen), rust: unrenewed(rust.seen) } : undefined;
  if (masked) assert.ok([0, 1].includes(masked.node) && masked.rust === 1, JSON.stringify(masked));
  if (SCRATCH) await writeFile(join(SCRATCH, `${name}-${format}.json`), JSON.stringify({ node: node.seen, rust: rust.seen }, null, 1));
  assert.ok(node.seen.runtime.assignments.length >= 2 && Object.keys(node.seen.messages).length >= 3 && node.seen.prompts.length >= 1, "the scene left something to compare");
  assert.deepEqual(rust.seen.runtime, node.seen.runtime, "the record");
  assert.deepEqual(rust.seen.messages, node.seen.messages, "the conversations");
  assert.deepEqual(rust.seen.tasks, node.seen.tasks, "the tasks");
  assert.deepEqual(prompts(rust.seen, "rust"), prompts(node.seen, "node"), "the prompts");
  return { node, rust };
}

for (const format of [2, 3]) {
  test(`the person stops the asker's turn while its hand-off waits for a turn: all of it ends stopped, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { node } = await both(t, format, "stop-asker", {
      calls: script({ asker: [hand("cloud"), HOLD], helper: [HOLD] }),
      rows: 2,
      steady: unstarted,
      drive: async (s) => {
        await s.send("walk", ASK);
        await s.until(async () => s.rows().length === 2 && await sent(s));
        assert.equal((await s.stop("walk")).status, 200);
      },
    });
    assert.deepEqual(node.s.rows().map((row) => [row.status, row.outcome, row.detail]), [["cancelled", "stopped", "Stopped by user"], ["cancelled", "stopped", "Stopped before it started"]]);
  });
}

const running = (s) => s.rows().length === 2 && s.rows()[0].status === "waiting" && s.rows()[1].status === "running";

for (const format of [2, 3]) {
  test(`the person stops the asker after its turn ended, while the teammate works: both end stopped and the teammate's turn is cut, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { node } = await both(t, format, "stop-waiting-asker", {
      calls: script({ asker: [hand("cloud")], helper: [HOLD] }),
      rows: 2,
      startOrder: true,
      drive: async (s) => {
        await s.send("walk", ASK);
        await s.until(() => running(s));
        await prompted(s, "Brief from @walk");
        assert.equal((await s.stop("walk")).status, 200);
      },
    });
    assert.deepEqual(node.s.rows().map((row) => [row.status, row.outcome]), [["cancelled", "stopped"], ["cancelled", "stopped"]]);
  });

  test(`the person stops the teammate's turn: its row ends stopped and the asker is woken with that, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { node } = await both(t, format, "stop-teammate", {
      calls: script({ asker: [hand("cloud")], helper: [HOLD] }),
      rows: 2,
      drive: async (s) => {
        await s.send("walk", ASK);
        await s.until(() => running(s));
        await prompted(s, "Brief from @walk");
        assert.equal((await s.stop("cloud", await workThread(s))).status, 200);
      },
    });
    assert.deepEqual(node.s.rows().map((row) => [row.status, row.outcome]), [["completed", "done"], ["cancelled", "stopped"]]);
  });
}

/** The command line of the engine process the place started for `bot`'s turn: the one whose tools are that bot's. */
async function engineOf(place, bot) {
  let found;
  await waitFor(async () => {
    const files = (await readdir(place.root)).filter((one) => one.startsWith("argv-"));
    for (const file of files) {
      const args = (await readFile(join(place.root, file), "utf8")).split("\0");
      const at = args.indexOf("--mcp-config");
      if (at < 0) continue;
      const agents = await readFile(args[at + 1], "utf8").then((text) => JSON.parse(text).mcpServers.agents, () => undefined);
      if (agents?.env?.OMB_BOT_ID === bot) { found = args; return true; }
    }
    return false;
  }, 30_000);
  return found;
}

for (const format of [2, 3]) {
  test(`a bot handing the stopped request to the teammate whose work the person stopped is refused in Node's words, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const answers = {};
    const sides = {};
    for (const kind of ["node", "rust"]) {
      sides[kind] = await play(t, kind, format, {
        names: ["walk", "cloud", "stay"], rows: 3, calls: script({ asker: [HOLD], helper: [HOLD] }),
        steady: unstarted,
        drive: async (s) => {
          const input = { bot_ids: [s.place.bot("cloud")], message: BRIEF };
          await s.send("walk", ASK);
          await s.until(() => s.rows().length === 1);
          await s.send("stay", ASK);
          await s.until(() => s.rows().length === 2);
          const [walking, staying] = [await engineOf(s.place, s.place.bot("walk")), await engineOf(s.place, s.place.bot("stay"))];
          const first = await toolAnswer(walking, "coordinate_bots", input);
          await s.until(() => s.rows().length === 3);
          assert.equal((await s.stop("walk")).status, 200);
          await s.until(() => s.rows().some((row) => row.status === "cancelled" && row.parent_id));
          const refused = await toolAnswer(staying, "coordinate_bots", input);
          const other = await toolAnswer(staying, "coordinate_bots", { ...input, message: "Count the invoices instead." });
          const names = new Map([[s.place.bot("walk"), "bot:walk"], [s.place.bot("cloud"), "bot:cloud"], [s.place.bot("stay"), "bot:stay"], [await workThread(s), "thread:work"]]);
          answers[kind] = JSON.parse(JSON.stringify({ first, refused, other }).replace(UUID, (id) => names.get(id) ?? "<id>").replace(TIME, "<time>"));
          await s.place.releaseCalls();
        },
      });
    }
    assert.deepEqual(answers.rust, answers.node);
    assert.match(JSON.stringify(answers.node.refused), /stopped this teammate's work/u);
    assert.deepEqual(sides.rust.seen.runtime, sides.node.seen.runtime);
    assert.deepEqual(sides.rust.seen.messages, sides.node.seen.messages);
    assert.deepEqual(sides.rust.seen.tasks, sides.node.seen.tasks);
  });
}
