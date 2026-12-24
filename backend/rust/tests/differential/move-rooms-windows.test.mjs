// The paths in a sent row's fields when the sender's folder is a Windows one (or names its parts with `\`): pinned Node's rule is
// that a path is inside the folder when it is, with `\` read as `/`, and for a Windows folder with case folded, the folder or a valid path below it.
import assert from "node:assert/strict";
import { test } from "node:test";
import { callers, OWNER, view } from "./cloud-send-callers.mjs";
import { NAMES, answered, arrange, conversations, post, send, state, user } from "./chat-merge-rig.mjs";
import { keptWhole } from "./move-rooms-rig.mjs";

const SOURCES = [
  String.raw`C:\Users\Sender\.openmausbot`, "c:/Users/Sender/data", "D:\\", "E:/", String.raw`\\host\share\omb`, String.raw`\\host\share`,
  String.raw`C:\Users\Zoë\İstanbul`, String.raw`C:\ΑΣ\Σ`, String.raw`C:\Users\a b\data dir`, "C:\\Users\\Sender\\.openmausbot\\", String.raw`C:\Users\Sender\\.openmausbot`,
  "/sender/da\\ta", String.raw`C:\Users\Sender\e\u0301`, `C:\\Users\\\u{1F600}\\d`,
];

const tails = [
  "", "\\", "/", "\\attachments\\a.png", "/attachments/a.png", "\\attachments/mixed\\a.png", "\\a\\b\\c.txt", "\\sub dir\\é.png", "\\\u{1F600}.png", "\\ΑΣ.png", "\\İ.png",
  "\\\\x", "//x", "\\.\\x", "\\..\\x", "\\a\\..\\x", "\\a\\.\\b", "\\con.txt", "\\CON", "\\aux.x.y", "\\com1", "\\com0", "\\lpt9.txt", "\\a:b", "\\a.", "\\a ", "\\a.b ", "\\.hidden", "\\\u0000x", "\\" + "d\\".repeat(2100) + "e",
  "\\" + "d\\".repeat(2040) + "e", "x", ".x", "-other\\a.png", "\\a\\", "\\a\\\\b", "\\ a",
];

/** The same text with a case Node folds and one it does not. */
const cases = (source) => [source, source.toUpperCase(), source.toLowerCase(), source.replace(/[a-z]/g, (c, i) => (i % 2 ? c.toUpperCase() : c))];

function fields(path) {
  return {
    attachments: [{ path, name: "x", mime: "image/png", kind: "image" }], images: [{ path }], fileAttachments: [{ localPath: path, other: `${path}-other` }],
    file: { filePath: path, cwd: path }, card: { kind: "x", localPath: path, nested: [{ home: path, note: path }] },
  };
}

const variants = (source) => cases(source).flatMap((root, c) => tails.map((tail, t) => ({ name: `${c}-${t}`, path: tail ? `${root.replace(/[\\/]$/, "")}${tail}` : root })));

for (const format of [2, 3]) {
  test(`paths in a row's fields move from a Windows folder as Node moves them, format ${format}`, { skip: process.platform === "win32", timeout: 1_800_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange });
    const { list } = await conversations(found);
    const side = list.find((entry) => entry.rows.some((row) => row.text === "side 0"));
    let parent = side.rows.at(-1).id, n = 0;
    for (const source of SOURCES) {
      const rows = variants(source).map(({ name, path }) => {
        const row = user(`win-${n}-${name}`, 70_000 + n, parent, fields(path));
        parent = row.id;
        n += 1;
        return row;
      });
      const [theirs, ours] = await post(found, OWNER, send(source, [{ ...side, rows: [...side.rows, ...rows], leaf: rows.at(-1).id, sent: false }]));
      assert.equal(theirs.status, 200, `Node takes ${JSON.stringify(source)}`);
      assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), JSON.stringify(source));
      assert.equal(ours.status, 200);
      assert.equal(answered(ours).body.messages, rows.length);
    }
    const [node, rust] = [await state(found, 0, format), await state(found, 1, format)];
    for (const part of ["db", "registry", "bots"]) assert.deepEqual(rust[part], node[part], part);
    const moved = node.db.rows.filter((row) => row.id.startsWith("win-") && row.json.includes("<dir>")).length;
    console.log(`${n} rows from ${SOURCES.length} folders; Node moved the path of ${moved}`);
    assert.ok(moved >= 100, `many rows are moved: ${moved}`);
  });

  test(`rows from a Windows folder stay whole after a restart, a kill -9 and each opening the other's folder, and sent again add nothing, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const source = String.raw`C:\Users\Sender\.openmausbot`;
    await keptWhole(await callers(t, format, { names: NAMES, arrange }), format, source, (name) => `<attached-image path="${source}\\attachments\\${name}.png" />`);
  });
}
