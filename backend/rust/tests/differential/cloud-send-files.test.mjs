import assert from "node:assert/strict";
import { mkdir, mkdtemp, readdir, readFile, rm, symlink, truncate, utimes, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { callers, fetchBoth, OWNER, same, view } from "./cloud-send-callers.mjs";

const SECRET = "SENTINEL-outside-the-workspace";
const DAY = 24 * 60 * 60 * 1000;
const FILES = "/api/cloud-send/files";
const ODD = ["résumé.txt", "日本語.md", "\u{1F600}.txt", "\uFF5E.txt", "a b.txt", "-dash.txt", ".hidden", "UPPER.TXT", "z".repeat(200) + ".txt"];
const NOT_MOVED = ["trail.", "trail ", "a:b.txt", "CON.txt", "a\\b.txt", "node_modules/x.js", "MEMORY.md", "memory/note.md", "skills/s/SKILL.md", ".claude/settings.json", ".agents/a.md", ".grok/g.md"];

async function put(side, path, content = "x") {
  await mkdir(dirname(join(side.dir, path)), { recursive: true });
  await writeFile(join(side.dir, path), content);
}

async function lay(found, outside) {
  const { one, two } = found.live.ids;
  for (const side of found.sides) {
    await put(side, `workspaces/${one}/plain.txt`, "hello");
    await put(side, `workspaces/${one}/empty.txt`, "");
    await put(side, `workspaces/${one}/deep/er/still/file.bin`, Buffer.from(Array.from({ length: 1000 }, (_, i) => i % 251)));
    await put(side, `workspaces/${one}/big.bin`, Buffer.alloc(300_000, 7));
    for (const name of ODD) await put(side, `workspaces/${one}/${name}`, name);
    for (const name of NOT_MOVED) await put(side, `workspaces/${one}/${name}`, name).catch(() => {});
    await put(side, `task-workspaces/${one}/thread-a/out.txt`, "task");
    await put(side, `task-workspaces/${one}/thread-a/.claude/skills.json`, "{}");
    await put(side, `task-workspaces/${one}/thread-b/node_modules/m/i.js`, "x");
    await put(side, `workspaces/${one}/shared.txt`, "same");
    await symlink(join(outside, "secret.txt"), join(side.dir, `workspaces/${one}/link-file.txt`));
    await symlink(join(side.dir, `workspaces/${one}/plain.txt`), join(side.dir, `workspaces/${one}/link-inside.txt`));
    await symlink(join(outside, "folder"), join(side.dir, `workspaces/${one}/link-folder`));
    await symlink(join(outside, "folder"), join(side.dir, `workspaces/${two}`));
    await put(side, "config.json.keep", "not a bot file");
    await put(side, "logins-key", SECRET);
  }
}

/** The listing with the disk's free space, which moves between two calls, checked apart. */
async function listing(found, path = FILES, caller = OWNER, linked = null) {
  const [theirs, ours] = await fetchBoth(found, caller, "GET", path);
  const spaced = (answer, index) => {
    const body = JSON.parse(answer.bytes.toString());
    if (linked !== null) {
      // Pinned Node lists the files of a bot folder that is a link; this server walks no link, however it starts.
      const through = body.files.filter((file) => file.path.startsWith(`workspaces/${linked}/`));
      assert.equal(through.length, index === 0 ? 1 : 0, `files listed through the link ${linked}`);
      body.files = body.files.filter((file) => !through.includes(file));
    }
    const { freeBytes, volumeBytes } = body.space;
    assert.ok(Number.isSafeInteger(freeBytes) && freeBytes >= 0 && freeBytes <= volumeBytes, JSON.stringify(body.space));
    return { freeBytes, volumeBytes, answer: { ...answer, bytes: Buffer.from(JSON.stringify({ ...body, space: null })) } };
  };
  const [node, rust] = [spaced(theirs, 0), spaced(ours, 1)];
  assert.equal(rust.volumeBytes, node.volumeBytes);
  assert.ok(Math.abs(rust.freeBytes - node.freeBytes) < 256 * 1024 * 1024, "free space of one disk, read a moment apart");
  assert.deepEqual(view(found.sides[1], rust.answer), view(found.sides[0], node.answer), `${caller} GET ${path}`);
  return JSON.parse(ours.bytes.toString()).files;
}

const part = (path, offset, length) => `${FILES}?path=${encodeURIComponent(path)}&offset=${offset}&length=${length}`;

for (const format of [2, 3]) {
  test(`cloud-send files, format ${format}: the listing`, { timeout: 600_000 }, async (t) => {
    const found = await callers(t, format, { names: ["one", "two"] });
    const outside = await mkdtemp(join(tmpdir(), "omb-cloud-send-files-"));
    t.after(() => rm(outside, { recursive: true, force: true }));
    await mkdir(join(outside, "folder"));
    await writeFile(join(outside, "secret.txt"), SECRET);
    await writeFile(join(outside, "folder", "inside.txt"), SECRET);
    await lay(found, outside);
    const { one, two } = found.live.ids;
    const files = await listing(found, FILES, OWNER, two);
    const paths = files.map((file) => file.path);
    for (const name of ["plain.txt", "empty.txt", "deep/er/still/file.bin", "big.bin", ...ODD]) assert.ok(paths.includes(`workspaces/${one}/${name}`), name);
    assert.ok(paths.includes(`task-workspaces/${one}/thread-a/out.txt`));
    for (const name of NOT_MOVED) assert.ok(!paths.includes(`workspaces/${one}/${name}`), `${name} is carried otherwise or not portable`);
    assert.ok(!paths.some((path) => /link-|inside\.txt|logins-key|config\.json|node_modules|\.claude/u.test(path)), paths.join());
    assert.equal(JSON.stringify(files).includes(SECRET), false);
    await listing(found, `${FILES}?bot=${one}`);
    await listing(found, `${FILES}?bot=${two}`, OWNER, two);
    await listing(found, `${FILES}?bot=no%20such`, OWNER, two);
    await same(found, OWNER, "GET", `${FILES}?bot=${one}&path=`);
  });

  test(`cloud-send files, format ${format}: a file that changes, shrinks or is removed between two listings`, { timeout: 600_000 }, async (t) => {
    const found = await callers(t, format, { names: ["one"] });
    const outside = await mkdtemp(join(tmpdir(), "omb-cloud-send-files-"));
    t.after(() => rm(outside, { recursive: true, force: true }));
    await mkdir(join(outside, "folder"));
    await writeFile(join(outside, "secret.txt"), SECRET);
    await lay(found, outside);
    const { one } = found.live.ids;
    const target = `workspaces/${one}/big.bin`;
    const before = await listing(found);
    for (const side of found.sides) await writeFile(join(side.dir, target), Buffer.alloc(300_000, 9));
    const changed = await listing(found);
    assert.notEqual(changed.find((file) => file.path === target).sha256, before.find((file) => file.path === target).sha256);
    for (const side of found.sides) await truncate(join(side.dir, target), 10);
    assert.equal((await listing(found)).find((file) => file.path === target).size, 10);
    for (const side of found.sides) await rm(join(side.dir, target));
    assert.ok(!(await listing(found)).some((file) => file.path === target));
    for (const side of found.sides) await rm(join(side.dir, `workspaces/${one}`), { recursive: true });
    await listing(found);
  });

  test(`cloud-send files, format ${format}: one part of one file`, { timeout: 600_000 }, async (t) => {
    const found = await callers(t, format, { names: ["one", "two"] });
    const outside = await mkdtemp(join(tmpdir(), "omb-cloud-send-files-"));
    t.after(() => rm(outside, { recursive: true, force: true }));
    await mkdir(join(outside, "folder"));
    await writeFile(join(outside, "secret.txt"), SECRET);
    await writeFile(join(outside, "folder", "inside.txt"), SECRET);
    await lay(found, outside);
    const { one, two } = found.live.ids;
    const base = `workspaces/${one}`;
    const served = [];
    for (const [path, offset, length] of [
      [`${base}/plain.txt`, 0, 5], [`${base}/plain.txt`, 0, 1], [`${base}/plain.txt`, 1, 3], [`${base}/plain.txt`, 5, 5], [`${base}/plain.txt`, 99, 5], [`${base}/plain.txt`, 4, 100],
      [`${base}/empty.txt`, 0, 10], [`${base}/deep/er/still/file.bin`, 995, 100], [`${base}/big.bin`, 0, 8 * 1024 * 1024], [`${base}/big.bin`, 299_999, 8 * 1024 * 1024],
      [`${base}/big.bin`, 8 * 1024 * 1024, 1], [`${base}/big.bin`, 2 ** 53 - 1, 1], [`${base}/big.bin`, 2 ** 53, 1], [`${base}/big.bin`, 2 ** 63, 1], [`${base}/big.bin`, 1e30, 1],
      ...ODD.map((name) => [`${base}/${name}`, 0, 100]), [`task-workspaces/${one}/thread-a/out.txt`, 0, 10],
    ]) served.push(await same(found, OWNER, "GET", part(path, offset, length)));
    assert.equal(served[0].bytes.toString(), "hello");
    assert.equal(served[2].bytes.toString(), "ell");
    for (const [offset, length] of [[0, 0], [0, 8 * 1024 * 1024 + 1], [-1, 5], [0, -1], [1.5, 5], [0, 1.5], ["abc", 5], [0, "abc"], ["", 5], [0, ""], [" 2 ", 2], ["0x2", 2], ["1e1", 2], ["-0", 2], ["Infinity", 2], ["NaN", 2]]) {
      await same(found, OWNER, "GET", `${FILES}?path=${base}/plain.txt&offset=${offset}&length=${length}`);
    }
    for (const query of [
      `path=${base}/plain.txt`, `path=${base}/plain.txt&offset=0`, `path=${base}/plain.txt&length=5`, "offset=0&length=5", "path=&offset=0&length=5",
      `path=${base}/plain.txt&offset=9&length=5&offset=0`, `path=${base}/empty.txt&path=${base}/plain.txt&offset=0&length=5`, `path=${base}/plain.txt&offset=0&length=5&bot=${one}`,
      `path=${encodeURIComponent(`${base}/plain.txt`)}&offset=0&length=5&scope=gone`,
    ]) {
      if (query.includes("path=")) await same(found, OWNER, "GET", `${FILES}?${query}`);
      else await listing(found, `${FILES}?${query}`, OWNER, two);
    }
    const refused = [
      `${base}/link-file.txt`, `${base}/link-inside.txt`, `${base}/link-folder/inside.txt`, `workspaces/${two}/inside.txt`, `${base}/missing.txt`,
      `${base}/node_modules/x.js`, `${base}/MEMORY.md`, `${base}/memory/note.md`, `${base}/.claude/settings.json`, `${base}/trail.`, `${base}/a:b.txt`, `${base}/CON.txt`, `${base}/a\\b.txt`,
      `${base}/../${two}/x`, `${base}/../../config.json`, `${base}/./plain.txt`, `${base}//plain.txt`, `/${base}/plain.txt`, `${base}/plain.txt/`, `${base}/plain.txt/x`,
      "config.json", "logins-key", "bot-link.json", "registry.db", "messages.db", "sessions.json", "config.json.keep", "workspaces", `workspaces/${one}`, `task-workspaces/${one}`, "tmp/move-files/x.partial",
      "workspaces/not a bot id/x.txt", `workspaces/${"a".repeat(129)}/x.txt`, `${base}/${"a/".repeat(2100)}x.txt`, `${base}/%2e%2e/%2e%2e/config.json`, `${base}/plain.txt%00`, `${base}/plain.txt\0`,
    ];
    for (const path of refused) {
      const answer = await same(found, OWNER, "GET", part(path, 0, 100));
      assert.equal(answer.bytes.includes(SECRET), false, path);
      assert.equal(answer.status, 404, path);
    }
    for (const folder of [`${base}/deep`, `${base}/deep/er`]) {
      // Pinned Node answers a folder with 500 and the operating system's message; this server says there is no such file.
      const [theirs, ours] = await fetchBoth(found, OWNER, "GET", part(folder, 0, 100));
      assert.deepEqual([theirs.status, ours.status], [500, 404]);
      assert.deepEqual(view(found.sides[1], ours).body, { error: "no such bot file" });
    }
    for (const method of ["HEAD", "PUT", "DELETE", "PATCH"]) await same(found, OWNER, method, part(`${base}/plain.txt`, 0, 5));
    for (const side of found.sides) await writeFile(join(side.dir, `${base}/plain.txt`), "hello, and more");
    await same(found, OWNER, "GET", part(`${base}/plain.txt`, 5, 100));
    for (const side of found.sides) await truncate(join(side.dir, `${base}/plain.txt`), 3);
    await same(found, OWNER, "GET", part(`${base}/plain.txt`, 5, 100));
    await same(found, OWNER, "GET", part(`${base}/plain.txt`, 2, 100));
  });

  test(`cloud-send files, format ${format}: stale partial files go where pinned Node removes them, through no link`, { timeout: 600_000 }, async (t) => {
    const found = await callers(t, format, { names: ["one"] });
    const outside = await mkdtemp(join(tmpdir(), "omb-cloud-send-files-"));
    t.after(() => rm(outside, { recursive: true, force: true }));
    await writeFile(join(outside, "old-target.partial"), "keep");
    const old = new Date(Date.now() - 2 * DAY);
    const names = ["old.partial", "new.partial", "old.other", "old.PARTIAL", "old.partial.txt"];
    for (const side of found.sides) {
      const folder = join(side.dir, "tmp", "move-files");
      await mkdir(folder, { recursive: true });
      for (const name of names) await writeFile(join(folder, name), "x");
      for (const name of ["old.partial", "old.other", "old.PARTIAL", "old.partial.txt"]) await utimes(join(folder, name), old, old);
      await mkdir(join(folder, "dir.partial"));
      await utimes(join(folder, "dir.partial"), old, old);
      await utimes(join(outside, "old-target.partial"), old, old);
      await symlink(join(outside, "old-target.partial"), join(folder, "link.partial"));
    }
    await listing(found);
    const left = async (side) => (await readdir(join(side.dir, "tmp", "move-files"))).sort();
    const [theirs, ours] = await Promise.all(found.sides.map(left));
    assert.deepEqual(ours, theirs);
    assert.ok(!ours.includes("old.partial") && ours.includes("new.partial") && ours.includes("old.other") && ours.includes("dir.partial"));
    assert.equal(await readFile(join(outside, "old-target.partial"), "utf8"), "keep");
    const old2 = new Date(Date.now() - 2 * DAY);
    for (const [index, side] of found.sides.entries()) {
      const far = join(outside, `elsewhere-${index}`, "move-files");
      await mkdir(far, { recursive: true });
      await writeFile(join(far, "far.partial"), "keep");
      await utimes(join(far, "far.partial"), old2, old2);
      await rm(join(side.dir, "tmp"), { recursive: true, maxRetries: 10 });
      await symlink(join(outside, `elsewhere-${index}`), join(side.dir, "tmp"));
    }
    await listing(found);
    const far = (index) => readdir(join(outside, `elsewhere-${index}`, "move-files"));
    assert.deepEqual(await far(0), [], "pinned Node removes a stale partial file through a linked tmp folder");
    assert.deepEqual(await far(1), ["far.partial"], "this server removes none through a link");
  });
}
