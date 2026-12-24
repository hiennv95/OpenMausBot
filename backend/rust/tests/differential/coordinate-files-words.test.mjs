// What `coordinate_bots` answers when its `files` are refused, case by case, the same on pinned Node and on Rust: the whole call is
// refused and nothing is sent, copied or charged. Run through verification/with-upstream.mjs.
import assert from "node:assert/strict";
import { mkdir, readFile, readdir, symlink, truncate, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { both, bot } from "./agents-rig.mjs";

const answers = async (rigged) => {
  const work = join(rigged.dir, "workspaces", rigged.ids.asker.bot);
  await mkdir(join(work, "sub"), { recursive: true });
  await mkdir(join(rigged.dir, "outside"), { recursive: true });
  for (const name of ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt"]) await writeFile(join(work, name), `${name}\n`);
  await writeFile(join(work, "blob.bin"), Buffer.from([0, 1, 2, 3]));
  await writeFile(join(work, "huge.txt"), "");
  await truncate(join(work, "huge.txt"), 101 * 1024 * 1024);
  await writeFile(join(rigged.dir, "outside", "secret.txt"), "outside\n");
  await symlink(join(rigged.dir, "outside", "secret.txt"), join(work, "link.txt"));
  const out = {};
  const peer = rigged.ids.peer.bot;
  const cases = {
    six: { files: ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt"] },
    missing: { files: ["missing.txt"] },
    goodThenMissing: { files: ["a.txt", "missing.txt"] },
    outside: { files: ["../outside/secret.txt"] },
    link: { files: ["link.txt"] },
    directory: { files: ["sub"] },
    binary: { files: ["blob.bin"] },
    huge: { files: ["huge.txt"] },
    blank: { files: ["  "] },
    notText: { files: [7] },
    notList: { files: "a.txt" },
    withAnswers: { files: ["a.txt"], answers: [{ id: "x", text: "y" }] },
    etc: { files: ["/etc/hosts"] },
  };
  for (const [label, extra] of Object.entries(cases)) out[label] = await rigged.tools("coordinate_bots", { bot_ids: [peer], message: "Count this week's orders.", ...extra });
  const entries = async (folder) => (await readdir(folder).catch(() => [])).sort();
  out.store = await entries(join(rigged.dir, "attachments"));
  out.ledger = await readFile(join(rigged.dir, "handoff-files.json"), "utf8").catch(() => null);
  return JSON.parse(JSON.stringify(out).replaceAll(rigged.dir, "<dir>").replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gu, "<id>"));
};

test("coordinate_bots refuses its files in the same words as pinned Node and leaves nothing behind", { skip: process.platform === "win32", timeout: 300_000 }, async (t) => {
  const { node, rust } = await both(t, { bots: [bot("asker"), bot("peer")] }, answers);
  const apart = Object.keys(node).filter((key) => JSON.stringify(node[key]) !== JSON.stringify(rust[key]));
  assert.deepEqual(apart.map((key) => [key, node[key]?.result?.content?.[0]?.text ?? node[key], rust[key]?.result?.content?.[0]?.text ?? rust[key]]), []);
  if (process.env.OMB_SCRATCH) await writeFile(join(process.env.OMB_SCRATCH, "files-words.json"), JSON.stringify(node, null, 1));
  assert.match(JSON.stringify(node.six), /5/u);
  assert.deepEqual(rust, node);
});
