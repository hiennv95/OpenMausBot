// `attach_file`: a bot gives a file to its chat. The same scripted turn is played on pinned Node and on Rust on data formats 2 and 3:
// what the bot is answered, the conversation's rows, the frames a phone hears and the files the store holds (names with their
// random part masked, bytes, modes) must be equal. Run through verification/with-upstream.mjs.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdir, readFile, readdir, stat, symlink, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { ASK, play } from "./coordinate-edge-rig.mjs";

const PNG = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==", "base64");
const attach = (input) => ({ name: "attach_file", server: "agents", input });

const prepare = async (root, seeded, work) => {
  await mkdir(join(work, "sub"), { recursive: true });
  await mkdir(join(root, "outside"), { recursive: true });
  await writeFile(join(work, "report.txt"), "Counted 42 orders.\n");
  await writeFile(join(work, "code.rs"), "fn main() {}\n");
  await writeFile(join(work, "pic.png"), PNG);
  await writeFile(join(work, "blob.bin"), Buffer.from([0, 1, 2, 3]));
  await writeFile(join(work, "empty.txt"), "");
  await writeFile(join(root, "outside", "secret.txt"), "outside\n");
  await symlink(join(root, "outside", "secret.txt"), join(work, "link.txt"));
};

const CASES = [
  attach({ path: "report.txt" }),
  attach({ path: "report.txt", name: "  Orders summary.txt " }),
  attach({ path: "code.rs" }),
  attach({ path: "pic.png" }),
  attach({ path: "pic.png", name: "photo" }),
  attach({ path: "blob.bin" }),
  attach({ path: "empty.txt" }),
  attach({ path: "missing.txt" }),
  attach({ path: "sub" }),
  attach({ path: "../outside/secret.txt" }),
  attach({ path: "link.txt" }),
  attach({ path: "/etc/hosts" }),
  attach({ path: "   " }),
  attach({}),
];

const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gu;

async function store(dir) {
  const out = [];
  for (const name of (await readdir(join(dir, "attachments")).catch(() => [])).sort()) {
    const full = join(dir, "attachments", name);
    const info = await stat(full);
    out.push(`${name.replace(UUID, "<id>")} ${(info.mode & 0o777).toString(8)} ${createHash("sha256").update(await readFile(full)).digest("hex")}`);
  }
  return out.sort();
}

/** Rust writes a tool's row when the tool is called and not again with its answer; the answers are compared in attach-file-words.test.mjs. */
const toolRows = (key, value) => (key === "tool" && value?.name === "attach_file" ? { name: value.name } : value);

const frames = (heard, place) => heard.frames.filter((frame) => frame.message?.attachments).map((frame) => JSON.stringify({ kind: frame.kind, message: { ...frame.message, id: undefined, at: undefined } }).replaceAll(place.project, "<project>").replaceAll(place.dir, "<dir>").replaceAll(place.root, "<dir>").replaceAll("/private<", "<").replace(UUID, "<id>")).sort();

for (const format of [2, 3]) {
  test(`attach_file gives the chat a file and refuses the rest in the same words on format ${format}`, { timeout: 300_000 }, async (t) => {
    const results = {};
    for (const kind of ["node", "rust"]) {
      const { seen, s } = await play(t, kind, format, {
        names: ["walk"], rows: 0,
        calls: () => ({ [`).\n\n${ASK}`]: CASES }),
        drive: async (s) => {
          const thread = await s.projectThread("walk");
          await prepare(s.place.root, s.place.seeded, s.place.project);
          await s.sendTo("walk", thread, ASK);
          await s.until(async () => (await s.messages(thread)).some((row) => row.kind === "digest"), 120_000);
          await s.sendTo("walk", thread, "And another turn after the files");
          await s.until(async () => (await s.messages(thread)).filter((row) => row.kind === "digest").length === 2, 120_000);
        },
      });
      results[kind] = { seen: JSON.parse(JSON.stringify(seen, toolRows).replaceAll("/private<", "<").replaceAll("/private/", "/").replace(UUID, "<id>")), store: await store(s.place.dir), frames: frames(s.heard, s.place) };
    }
    if (process.env.OMB_SCRATCH) await writeFile(join(process.env.OMB_SCRATCH, `attach-${format}.json`), JSON.stringify(results, null, 1));
    assert.deepEqual(results.rust.seen.messages, results.node.seen.messages, "the conversation");
    assert.deepEqual(results.rust.store, results.node.store, "the files in the store");
    assert.deepEqual(results.rust.frames, results.node.frames, "the frames");
    assert.ok(results.node.store.length >= 4, "the scene stored files");
  });
}
