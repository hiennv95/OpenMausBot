// The paths in the text of a sent row, as pinned Node moves them: `<attached-…>` tags that Node's Markdown parser reads as HTML, from a sender's folder to this one's.
import assert from "node:assert/strict";
import { once } from "node:events";
import { realpathSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { DatabaseSync } from "node:sqlite";
import { callers, OWNER, pair, view } from "./cloud-send-callers.mjs";
import { NAMES, answered, arrange, conversations, post, send, state, user } from "./chat-merge-rig.mjs";

/** A small generator that is the same on every run. */
function random(seed) {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = state;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/** The lines a message is made of: tags of every shape, and what Markdown does with the lines around them. */
export function vocabulary(source) {
  const tag = (kind, path, extra = "") => `<attached-${kind} path="${path}"${extra}/>`;
  const inside = (name) => `${source}/attachments/${name}`;
  return [
    tag("image", inside("a1.png")), tag("file", inside("a2.pdf")), tag("image", inside("a3.png"), ' name="three.png" '), tag("file", inside("a4.txt"), '\tname="four.txt"'),
    tag("image", inside("a5.png"), "  ").replace("/>", " />"), `<attached-image\tpath="${inside("a6.png")}" />`, `<attached-file  path="${inside("a7.bin")}"   />   `,
    tag("image", inside("sub/dir/a8.png")), tag("image", source), tag("image", `${source}/`), tag("image", inside("a&amp;b.png")), tag("image", inside("a&#9;b.png")),
    tag("image", inside("a&quot;b.png")), tag("image", inside("a&lt;b&gt;.png")), tag("image", inside("a&amp;amp;b.png")),
    tag("image", inside("a&b.png")), tag("image", inside("a<b.png")), tag("image", inside("a'b.png")), tag("image", inside("\u00e9\u{1F600}.png")),
    tag("image", inside("../x.png")), tag("image", inside("x.")), tag("image", inside("con.png")), tag("image", inside("a b.png")), tag("image", inside("a:b.png")),
    tag("image", "/other/data/attachments/a.png"), tag("file", `${source}-other/a.png`), tag("file", `${source}x/a.png`), tag("image", ""), tag("image", "relative/a.png"),
    `<attached-image path="${inside("open.png")}">`, `<ATTACHED-IMAGE path="${inside("up.png")}" />`, `<attached-image path='${inside("single.png")}' />`, `<attached-image path="${inside("trail.png")}" /> tail`,
    `  ${tag("image", inside("i2.png"))}`, `   ${tag("image", inside("i3.png"))}`, `    ${tag("image", inside("i4.png"))}`, `\t${tag("image", inside("tab.png"))}`, `> ${tag("image", inside("q.png"))}`, `- ${tag("image", inside("l.png"))}`,
    "hello there", "Some text, and more.", "1. first", "2) second", "# Heading", "---", "===", "***", "> quote", "- item", "* item", "+ item", "    code", "\tcode",
    "```", "```js", "````", "~~~", "~~~~", "``` `x` ```", "`code`", "a `b", "c` d", "*emphasis*", "_x_", "[ref]: http://example.test", "[link](http://x.test)", "<b>bold</b>", "<span", "x>",
    "<!-- comment -->", "<!--", "-->", "<pre>", "</pre>", "<div>", "</div>", "<script>", "</script>", "<style>", "<textarea>", "<?php", "?>", "<![CDATA[", "]]>", "<!DOCTYPE html>",
    "<pasted-text>", "</pasted-text>", "<p>", "<hr>", "\\", "a\\", "&amp;", "|a|b|", "|---|---|", ":::", "",
    "", "", "", "  ", "\t",
  ];
}

export function corpus(source, count, seed, pool = () => true, longest = 6) {
  const lines = vocabulary(source).filter(pool);
  const next = random(seed);
  const tags = lines.filter((line) => line.includes("<attached-"));
  return Array.from({ length: count }, () => {
    const size = 1 + Math.floor(next() * longest);
    const picked = Array.from({ length: size }, () => (next() < 0.4 ? tags : lines)[Math.floor(next() * (next() < 0.4 ? tags.length : lines.length))] ?? "");
    return picked.join(next() < 0.04 ? "\r\n" : "\n");
  });
}

const SOURCE = "/sender/data";

/** What this server reads: tags standing alone, text with nothing in it for Markdown, blank lines and fences. */
const simple = (line) => line === "" || line.startsWith("```") && !line.includes("`x`") || line === "~~~" || line === "~~~~" || /^[A-Za-z][A-Za-z ,.]*$/.test(line) || (/^<attached-(image|file)\s+path="[^"\r\n]*"/.test(line) && !line.startsWith(" ") && !line.startsWith("\t"));

const SETS = [
  ["every kind of line", () => corpus(SOURCE, 1500, 20260407), 150],
  ["lines this server reads, in longer messages", () => corpus(SOURCE, 2500, 20261224, simple, 9), 600],
];

for (const format of [2, 3]) for (const [label, make, least] of SETS) {
  test(`attachment tags in a sent row's text are moved as Node moves them or refused whole, ${label}, format ${format}`, { skip: process.platform === "win32", timeout: 1_800_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange });
    const { list } = await conversations(found);
    const side = list.find((entry) => entry.rows.some((row) => row.text === "side 0"));
    const parent = side.rows.at(-1).id;
    const texts = make();
    const served = [];
    const refused = [];
    for (const [n, text] of texts.entries()) {
      const row = user(`tag-${n}`, 50_000 + n, parent, { text });
      const [theirs, ours] = await post(found, OWNER, send(SOURCE, [{ ...side, rows: [row], leaf: row.id, sent: false }]));
      assert.equal(theirs.status, 200, `Node takes ${JSON.stringify(text)}`);
      assert.equal(answered(theirs).body.messages, 1);
      if (ours.status === 200) {
        assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), JSON.stringify(text));
        served.push(row.id);
      } else {
        assert.equal(ours.status, 501, JSON.stringify(text));
        assert.match(answered(ours).body.error, /Nothing was changed/);
        refused.push(text);
      }
    }
    const [node, rust] = await Promise.all([0, 1].map(async (i) => (await state(found, i, format)).db.rows.filter((row) => row.thread_id === side.threadId)));
    // A row's parent is the newest row before it, which differs where the other server refused an earlier text.
    const byId = (rows) => new Map(rows.map((row) => [row.id, { ...row, rowid: 0, json: JSON.stringify({ ...JSON.parse(row.json), parentId: undefined }) }]));
    const [wanted, got] = [byId(node), byId(rust)];
    let changed = 0;
    for (const id of served) {
      assert.deepEqual(got.get(id), wanted.get(id), `${id}: the row as stored`);
      if (wanted.get(id).text !== texts[Number(id.slice(4))]) changed++;
    }
    for (const [n, text] of texts.entries()) if (!served.includes(`tag-${n}`)) assert.equal(got.has(`tag-${n}`), false, `${JSON.stringify(text)} refused: nothing written`);
    const ceiling = texts.filter((text, n) => wanted.get(`tag-${n}`).text !== text).length;
    console.log(`served ${served.length} of ${texts.length}, of which Node changed the text of ${changed} (it changed ${ceiling} in all); refused ${refused.length}`);
    assert.ok(changed >= least, `many texts that Node changes are served: ${changed}`);
    assert.ok(refused.every((text) => text.includes("<attached-") && text.includes(SOURCE)), "only a text that names a path in the sender's folder is refused");
  });
}

async function reopened(found, how) {
  await how();
  found.sides[0] = found.live.live.node;
  found.sides[1] = found.live.live.rust;
  for (const [i, side] of found.sides.entries()) found.admin[i] = await pair(side, found.live.owner, ["admin", "client"]);
}

for (const format of [2, 3]) {
  test(`rows whose text holds tags stay whole after a restart, a kill -9 and each opening the other's folder, and sent again add nothing, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange });
    const f = found.live;
    const { list } = await conversations(found);
    const side = list.find((entry) => entry.rows.some((row) => row.text === "side 0"));
    const rowsOf = (count, label) => {
      let parent = side.leaf;
      return Array.from({ length: count }, (_, k) => {
        const row = user(`${label}-${k}`, 60_000 + k, parent, { text: `intro ${k}\n\n<attached-image path="${SOURCE}/attachments/${label}-${k}.png" />\n\n${"x".repeat(label === "big" ? 2000 : 1)}` });
        parent = row.id;
        return row;
      });
    };
    const body = (rows) => send(SOURCE, [{ ...side, rows, leaf: rows.at(-1).id, sent: false }]);
    // A server opens a copy of its folder at some starts, so rows it wrote before name the folder it had then.
    const earlier = [];
    const old = (value) => JSON.parse(earlier.reduce((text, dir) => text.split(dir).join("<dir>"), JSON.stringify(value)));
    const held = async (label) => {
      const [node, rust] = [await state(found, 0, format), await state(found, 1, format)];
      for (const part of ["db", "registry", "bots"]) assert.deepEqual(old(rust[part]), old(node[part]), `${label}: ${part}`);
    };
    const leaving = () => earlier.push(...found.sides.flatMap((side) => [realpathSync(side.dir), side.dir]));
    const small = body(rowsOf(30, "small"));
    const [theirs, ours] = await post(found, OWNER, small);
    assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs));
    assert.equal(answered(theirs).body.messages, 30);
    await held("after the send");
    const again = await post(found, OWNER, small);
    assert.deepEqual(view(found.sides[1], again[1]), view(found.sides[0], again[0]));
    assert.equal(answered(again[0]).body.messages, 0, "sent again adds nothing");
    leaving();
    await reopened(found, () => f.reboot());
    await held("after a restart");

    const big = body(rowsOf(1000, "big"));
    const count = () => {
      const db = new DatabaseSync(join(found.sides[1].dir, "messages.db"), { readOnly: true });
      try { return db.prepare("SELECT count(*) AS n FROM messages WHERE id LIKE 'big-%'").get().n; } finally { db.close(); }
    };
    const sending = post(found, OWNER, big).catch(() => null);
    const deadline = Date.now() + 30_000;
    while (count() === 0) {
      assert.ok(Date.now() < deadline, "no row was added");
      await new Promise((resolve) => setImmediate(resolve));
    }
    leaving();
    await reopened(found, async () => {
      f.live.rust.child.kill("SIGKILL");
      await once(f.live.rust.child, "exit");
      await sending;
      f.live.rust.lines.close();
      f.live.rust = await f.startRust(f.live.rust.dir);
    });
    assert.ok([0, 1000].includes(count()), `whole or nothing, not ${count()}`);
    const [a, b] = await post(found, OWNER, big);
    assert.deepEqual([a.status, b.status], [200, 200]);
    await held("after the kill and the send again");
    leaving();
    await reopened(found, () => f.cross());
    await held("each on the other's folder");
    const last = await post(found, OWNER, big);
    assert.equal(answered(last[0]).body.messages, 0);
    assert.equal(answered(last[1]).body.messages, 0, "sent again after crossing adds nothing");
  });
}
