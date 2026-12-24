// What a bot is answered when it calls `attach_file` in a person's turn, case by case, the same on pinned Node and on Rust:
// the bot's own folder is the place it may send from, so every refusal (outside the folders, `..`, a link, a directory, a device,
// a type the chat cannot show, a file over the limit, the eleventh in a turn, a bad argument) is compared word for word.
// Run through verification/with-upstream.mjs.
import assert from "node:assert/strict";
import { mkdir, symlink, truncate, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { both, bot } from "./agents-rig.mjs";

const PNG = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==", "base64");

const answers = async (rigged) => {
  const work = join(rigged.dir, "workspaces", rigged.ids.asker.bot);
  await mkdir(join(work, "sub", "deeper"), { recursive: true });
  await mkdir(join(rigged.dir, "outside"), { recursive: true });
  await mkdir(join(work, ".openmausbot-secrets"), { recursive: true });
  await writeFile(join(work, "report.txt"), "Counted 42 orders.\n");
  await writeFile(join(work, "notes.md"), "# notes\n");
  await writeFile(join(work, "code.rs"), "fn main() {}\n");
  await writeFile(join(work, "pic.png"), PNG);
  await writeFile(join(work, "blob.bin"), Buffer.from([0, 1, 2, 3]));
  await writeFile(join(work, "empty.txt"), "");
  await writeFile(join(work, "sub", "inner.txt"), "inner\n");
  await writeFile(join(work, ".openmausbot-secrets", "key.txt"), "secret\n");
  await writeFile(join(work, "huge.txt"), "");
  await truncate(join(work, "huge.txt"), 101 * 1024 * 1024);
  await writeFile(join(work, "huge.png"), "");
  await truncate(join(work, "huge.png"), 11 * 1024 * 1024);
  await writeFile(join(rigged.dir, "outside", "secret.txt"), "outside\n");
  await symlink(join(rigged.dir, "outside", "secret.txt"), join(work, "link.txt"));
  await symlink(join(rigged.dir, "outside"), join(work, "linkdir"));
  await symlink(join(work, "report.txt"), join(work, "inside-link.txt"));
  const token = rigged.token;
  const out = {};
  const ask = async (label, args) => { out[label] = await rigged.tools("attach_file", args); };
  const cases = {
    plain: { path: "report.txt" }, renamed: { path: "report.txt", name: "  Orders.txt " }, absolute: { path: join(work, "notes.md") },
    nested: { path: "sub/inner.txt" }, dotted: { path: "sub/../report.txt" }, code: { path: "code.rs" }, image: { path: "pic.png" },
    imageNamed: { path: "pic.png", name: "photo" }, binary: { path: "blob.bin" }, empty: { path: "empty.txt" },
    missing: { path: "missing.txt" }, directory: { path: "sub" }, parent: { path: "../outside/secret.txt" }, absoluteOutside: { path: join(rigged.dir, "outside", "secret.txt") },
    etc: { path: "/etc/hosts" }, link: { path: "link.txt" }, linkDir: { path: "linkdir/secret.txt" }, insideLink: { path: "inside-link.txt" },
    secret: { path: ".openmausbot-secrets/key.txt" }, huge: { path: "huge.txt" }, hugeImage: { path: "huge.png" },
    blank: { path: "   " }, noPath: {}, numberPath: { path: 7 }, nulPath: { path: "re\0port.txt" }, longName: { path: "report.txt", name: "x".repeat(300) },
    device: { path: "/dev/null" }, fifoLike: { path: "/dev/zero" }, url: { path: "https://example.com/a.txt" }, file: { path: "file://" + join(work, "report.txt") },
    tilde: { path: "~/report.txt" }, windows: { path: "C:\\report.txt" }, unc: { path: "\\\\host\\share\\a.txt" },
  };
  for (const [label, args] of Object.entries(cases)) await ask(label, args);
  for (let i = 0; i < 9; i += 1) await ask(`more${i}`, { path: "report.txt" });
  await ask("overTheLimit", { path: "report.txt" });
  out.noToken = await rigged.tools("attach_file", { path: "report.txt" }, { token: "x".repeat(64) });
  assert.ok(token);
  return JSON.parse(JSON.stringify(out).replaceAll(rigged.dir, "<dir>").replaceAll("/private<", "<").replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gu, "<id>"));
};

test("attach_file answers every case in a person's turn like pinned Node", { skip: process.platform === "win32", timeout: 300_000 }, async (t) => {
  const { node, rust } = await both(t, { bots: [bot("asker"), bot("peer")] }, answers);
  assert.match(JSON.stringify(node.plain), /Attached report\.txt \(19 bytes\)/u);
  assert.match(JSON.stringify(node.overTheLimit), /already attached 10 files/u);
  const apart = Object.keys(node).filter((key) => JSON.stringify(node[key]) !== JSON.stringify(rust[key]));
  assert.deepEqual(apart.map((key) => [key, node[key].result?.content?.[0]?.text, rust[key].result?.content?.[0]?.text]), []);
  assert.deepEqual(rust, node);
});
