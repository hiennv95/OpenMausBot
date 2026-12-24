// A hand-off that carries files: `coordinate_bots` with `files`. The asker's turn sends files from its project folder; the
// teammate gets copies in its own conversation's inbox when its turn starts, told they are data from another bot, and the line
// of the hand-off shows them as chips. Played on pinned Node and on Rust on data formats 2 and 3 and compared on the record,
// every conversation, the prompts, the ledger file (each server opens the other's), the inbox folders and the store, with
// names, bytes and modes. Run through verification/with-upstream.mjs.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { lstat, mkdir, readFile, readdir, stat, writeFile } from "node:fs/promises";
import { join, relative } from "node:path";
import { test } from "node:test";
import { ASK, both, send } from "./coordinate-many-rig.mjs";

const PNG = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==", "base64");
const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gu;

export async function treeOf(root) {
  const out = [];
  const walk = async (folder) => {
    for (const name of (await readdir(folder).catch(() => [])).sort()) {
      const full = join(folder, name);
      const info = await lstat(full);
      if (info.isDirectory()) { out.push(`${relative(root, full)}/ ${(info.mode & 0o777).toString(8)}`); await walk(full); }
      else out.push(`${relative(root, full)} ${(info.mode & 0o777).toString(8)} ${createHash("sha256").update(await readFile(full)).digest("hex")}`);
    }
  };
  await walk(root);
  return out;
}

/** What the files left on disk, ids named by where they first appear and the places' own folders by `<dir>`. */
export async function disk(place) {
  const names = new Map();
  const label = (text) => text.replaceAll(place.project ?? "\0", "<project>").replaceAll(place.dir, "<dir>").replaceAll(place.root, "<dir>").replaceAll("/private<", "<").replace(UUID, (id) => {
    const bot = Object.entries(place.seeded.bots).find(([, one]) => one === id)?.[0];
    const thread = Object.entries(place.seeded.threads).find(([, one]) => one === id)?.[0];
    if (!names.has(id)) names.set(id, bot ? `bot:${bot}` : thread ? `thread:${thread}` : `<id${names.size}>`);
    return names.get(id);
  });
  const ledger = JSON.parse(label(await readFile(join(place.dir, "handoff-files.json"), "utf8").catch(() => "null")));
  const scrub = (value) => (Array.isArray(value) ? value.map(scrub) : value && typeof value === "object" ? Object.fromEntries(Object.entries(value).map(([key, one]) => [key, key === "at" ? "<at>" : scrub(one)])) : value);
  const ledgerInfo = await stat(join(place.dir, "handoff-files.json")).then((info) => (info.mode & 0o777).toString(8), () => null);
  const inboxes = (await treeOf(join(place.dir, "task-workspaces"))).filter((line) => line.includes("inbox")).map(label);
  const store = (await treeOf(join(place.dir, "attachments"))).map(label).sort();
  return { ledger: scrub(ledger), ledgerInfo, inboxes, store };
}

export const write = async (project) => {
  await writeFile(join(project, "report.txt"), "Counted 42 orders.\n");
  await writeFile(join(project, "pic.png"), PNG);
  await writeFile(join(project, "data.csv"), "a,b\n1,2\n");
  await mkdir(join(project, "sub"), { recursive: true });
  await writeFile(join(project, "sub", "report.txt"), "a second report with the same name\n");
};

for (const format of [2, 3]) {
  for (const [name, files] of [["two files", ["report.txt", "data.csv"]], ["two files of one name and a repeat", ["report.txt", "sub/report.txt", "report.txt", "data.csv"]]]) {
    test(`a hand-off carries ${name} to the teammate's inbox like pinned Node on format ${format}`, { timeout: 300_000 }, async (t) => {
      const { node, rust } = await both(t, format, `files-${files.length}`, {
        names: ["walk", "cloud"], rows: 2,
        calls: (seeded) => ({ [`).\n\n${ASK}`]: [send("cloud", "Count this week's orders.", { files })(seeded)] }),
        drive: async (s) => {
          const thread = await s.projectThread("walk");
          await write(s.place.project);
          await s.sendTo("walk", thread, ASK);
        },
      }, { inboxAsSet: true });
      const [left, right] = [await disk(node.s.place), await disk(rust.s.place)];
      if (process.env.OMB_SCRATCH) await writeFile(join(process.env.OMB_SCRATCH, `files-${files.length}-${format}.json`), JSON.stringify({ node: left, rust: right }, null, 1));
      assert.ok(left.inboxes.length >= 2, JSON.stringify(left));
      assert.deepEqual(right, left);
    });
  }
}
