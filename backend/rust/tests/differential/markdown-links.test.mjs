// Runs one corpus of made-up Markdown, hand-written and broken on purpose plus seeded random documents, through pinned
// Node's readers and the Rust ones (examples/markdown_links.rs) and compares what each finds: link targets with and
// without plain paths, image targets by offset, standalone HTML, closed fences, and every link decision. A target Rust
// finds that Node does not is a permission bug and fails the test; Rust may only find nothing for text over its limit.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import { upstreamPath } from "../../../../verification/upstream-source.mjs";

const reader = process.env.OMB_RUST_MARKDOWN_BIN
  ?? fileURLToPath(new URL("../../target/release/examples/markdown_links", import.meta.url));
const MAX_TEXT_BYTES = 64 * 1024;
const MAX_BLOCK_COST = 2 ** 28;
const MAX_LINE_PREFIX = 256;
const MAX_CONTAINER_MARKERS = 8192;
const MAX_PATH_CHARS = 4096;

function affordable(text) {
  if (Buffer.byteLength(text) > MAX_TEXT_BYTES) return false;
  let cost = 0;
  let run = 0;
  let markers = 0;
  for (const line of text.split(/\r\n|\r|\n/)) {
    const prefix = /^[ \t>\-*+.)0-9]*/.exec(line)[0];
    markers += prefix.replace(/[ \t]/g, "").length;
    if (prefix.length > MAX_LINE_PREFIX || markers > MAX_CONTAINER_MARKERS) return false;
    if (/^[ \t]*$/.test(line)) {
      cost += run * run;
      run = 0;
    } else {
      run += Buffer.byteLength(line) + 1;
    }
  }
  return cost + run * run <= MAX_BLOCK_COST;
}

const HAND = [
  "[a](one.md) ![b](two.png) [c][d]\n\n[d]: three.md\n[unused]: four.md",
  "[a][x]\n\n[x]: first.md\n[X]: second.md",
  "[ẞ][STRASSE]\n\n[strasse]: sharp.md\n[İ][i̇]\n\n[i̇]: dotted.md\n[Σ][ς]\n\n[σ]: sigma.md",
  "[r](C:\\Users\\me\\.openmausbot\\report.md)", "[r](C:\\.x)", "[r](<C:\\a\\(b\\).md>)", "[r](a\\.md)",
  "[r]\n\n[r]: C:\\x\\.y.md", "![i](D:\\p\\_q.png)", "[r](C:/a\\_b.md)", "[r](C:\\a&amp;\\_b.md)", "[r](C&#58;\\_x.md)",
  "![a [nested](x.md) b](C:\\img\\.png)", "![a](C:\\x\\.png \"t](C:\\y\\.png\")", "[a ](C:\\sp\\.md)", "[a\n](C:\\nl\\.md)",
  "> [q]: C:\\quoted\\.md\n>\n> [q]", "- [l](C:\\list\\.md)\n  [m]: C:\\m\\.md\n\n[m]",
  "see /tmp/out/report.md now", "see C:\\work\\notes.txt", "see \\\\server\\share\\a.pdf", "`/tmp/my folder/file`",
  "and/or, /etc, a/b.txt, x/tmp/a.md", "[/tmp/a/b.md](other.md)", "/tmp/a\\_b/c.md", "/tmp/a\\*b/c.md", "x:/tmp/a/b.md",
  "@/tmp/a/b.md ~/tmp/a/b.md -/tmp/a/b.md .tmp/a/b.md", "/tmp/a/b.md/ /tmp/a/b.mdx/c /tmp/a/b.c.d.e",
  "C:\\a\\b.txt.\nC:\\a\\.b \\\\s\\h\\x.y\\\\", "`C:\\Program Files\\x` `\\\\srv\\share` ` /a/b ` `/a/`",
  "**/tmp/a/b.md** _C:\\x\\y.md_", "# /tmp/h/x.md\n\nSetext /tmp/s/y.md\n---",
  "```\n[a](one.md)\n```", "    [a](one.md)", "`[a](one.md)`", "<div>\n[a](one.md)\n</div>", "<div>\n\n[a](one.md)\n</div>",
  "<a href=\"x.md\">x</a> [real](real.md)", "<http://example.com/a.md> <mailto:a@b.c> <C:\\x.md>", "[web](https://example.com/a.md) [rel](//host/a.md)",
  "[a](<one two.md>) [b](one%20two.md) [c](one\\ two.md)", "[a](x.md \"title\") [b](y.md 'title') [c](z.md (title))",
  "[a](x(y)z.md) [b](x(y.md) [c](x\\(y.md)", "[a](#frag) [b](?q) [c](file:///etc/hosts) [d](FILE:x)",
  "![a](x.png)![b](y.png)", "é😀 ![a](x.png) ![b][r]\n\n[r]: y.png", "![][e]\n\n[e]: <>", "[](empty.md) [x]()",
  "[[nested]](n.md) [a [b](inner.md) c](outer.md)", "[a](x.md\n\"t\")", "[a]\n(not-a-link.md)", "[a]: <x.md> \"t\"\n[a]",
  "*a [b](emph.md)* **[c](strong.md)**", "\\[a](esc.md) [b\\](c.md) [d](e\\).md)", "[a]( spaced.md )",
  "1. [o](ordered.md)\n2. ![p](ordered.png)", "> > > [deep](deep.md)", "\t[tab](tab.md)\n  \t[mix](mix.md)",
  "a\r\n[crlf](crlf.md)\r\n[d]: crlf-def.md\r\n[d]", "a\u2028[ls](ls.md)", "nul\u0000[n](nul.md)", "&lt;[x](ent.md)&gt;",
  "<attached-file path=\"a/b.txt\" name=\"b.txt\" />", "hi\n\n<attached-image path=\"x.png\" />\n\ntext", "hi <attached-file path=\"a\" />",
  "```\n<attached-file path=\"a\" />\n```", "<!--\n\n<attached-file path=\"a\" />", "  <attached-file path=\"a\" />  ",
  "a\n```js\nx", "> q\n\n~~~~\nx\n", "- a\n\n```\nx", "<div>\n\n```\nx", "```\nx\n```", "> ```\n> x", "- ```\n  x",
  "```\r\nwindows\r\n", "```\nx\n````", "`` ` ``\n```", "````md\n```\ninner\n```", "plain", "~~~ info `ticks`\nok", "```\n\n\n",
];

const BROKEN = [
  "[".repeat(2000) + "](x.md)", "](".repeat(3000), "![".repeat(1500) + "x" + "](y.png)".repeat(1500), "<".repeat(5000) + "a",
  "*".repeat(4000) + "a" + "*".repeat(4000), "`".repeat(3000) + "x", "> ".repeat(3000) + "[q](deep.md)", "- ".repeat(2000) + "x",
  "[a](" + "(".repeat(40) + "x.md" + ")".repeat(40) + ")", "[a](" + "(".repeat(33) + "x.md" + ")".repeat(33) + ")",
  "/" + "a/".repeat(3000) + "b.md", "/" + "a\\.".repeat(4000), "C:\\" + "a\\".repeat(3000) + "b.txt", "\\\\" + "s\\".repeat(3000) + "x.y",
  "[x]: " + "a".repeat(10000) + ".md\n[x]", "&#" + "9".repeat(20) + ";[a](x.md)", "&" + "a".repeat(40) + ";[a](x.md)",
  "[a](C:\\" + "\\_".repeat(3000) + ".md)", "\u{10FFFF}[a](\u{10FFFF}.md)\uFFFD", "[a](x.md)".repeat(5000),
];

function prng(seed) {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = state;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const TOKENS = ["[", "]", "(", ")", "!", "<", ">", "`", "```", "~~~", "*", "_", "\\", "\\\\", "/", ":", "C:", "C:\\", "\\.", "\\_",
  "&amp;", "&#58;", "&x;", " ", "  ", "\t", "\n", "\n\n", "\r\n", "> ", "- ", "1. ", "    ", "#", "\"", "'", "a", "b.md", "x.png",
  "tmp", "/tmp/a/b.md", "out/", ".md", ".", "..", "@", "+", "~", "-", "é", "😀", "\u2028", "<div>", "<!--", "-->", "[d]:", "[d]", "%20", "?", "#f"];

function randomDocuments(count, seed) {
  const next = prng(seed);
  return Array.from({ length: count }, () => {
    let text = "";
    const length = 1 + Math.floor(next() * 60);
    for (let at = 0; at < length; at++) text += TOKENS[Math.floor(next() * TOKENS.length)];
    return text;
  });
}

async function rustReader() {
  const child = spawn(reader, [], { stdio: ["pipe", "pipe", "inherit"] });
  const lines = createInterface({ input: child.stdout });
  const pending = [];
  lines.on("line", (line) => pending.shift()?.(JSON.parse(line)));
  const ask = (request) => new Promise((resolve) => {
    pending.push(resolve);
    child.stdin.write(JSON.stringify(request) + "\n");
  });
  const close = async () => {
    child.stdin.end();
    await once(child, "exit");
    lines.close();
  };
  return { ask, close };
}

const sorted = (list) => [...list].sort();
const attempt = (read) => {
  try {
    return { ok: true, value: read() };
  } catch {
    return { ok: false };
  }
};
const brief = (text) => JSON.stringify(text.length > 120 ? text.slice(0, 120) + "…" : text);

test("Rust reads every link, image, tag and fence of the Markdown corpus as pinned Node does", { timeout: 600_000 }, async (t) => {
  const node = await import(pathToFileURL(upstreamPath("backend/rust/tests/fixtures/markdown-oracle.mjs")).href);
  const rust = await rustReader();
  t.after(() => rust.close());
  const corpus = [...HAND, ...BROKEN, ...randomDocuments(1500, 9726)];
  assert.ok(corpus.filter(affordable).length >= corpus.length - BROKEN.length, "nearly every document is read, not refused");
  const wider = [];
  const narrower = [];
  const other = [];
  let compared = 0;
  let nodeFailed = 0;
  for (const text of corpus) {
    const tooLarge = !affordable(text);
    for (const plainPaths of [false, true]) {
      const theirs = attempt(() => node.renderedTargets(text, plainPaths));
      const found = await rust.ask({ text, plainPaths });
      if (!theirs.ok) {
        nodeFailed += 1;
        if (found !== null && found.length) wider.push(`${brief(text)} plain=${plainPaths}: Node fails and grants nothing, Rust finds ${JSON.stringify(found)}`);
        continue;
      }
      if (found === null) {
        if (!tooLarge) other.push(`targets refused under the limit ${brief(text)}`);
        continue;
      }
      const expected = sorted(theirs.value);
      const extra = sorted(found).filter((target) => !expected.includes(target));
      const missing = expected.filter((target) => !found.includes(target) && target.length <= MAX_PATH_CHARS);
      if (extra.length) wider.push(`${brief(text)} plain=${plainPaths}: Rust also finds ${JSON.stringify(extra)}`);
      if (missing.length) narrower.push(`${brief(text)} plain=${plainPaths}: Rust misses ${JSON.stringify(missing)}`);
      compared += 1;
    }
    const offsets = attempt(() => node.imageOffsets(text));
    for (const offset of offsets.ok ? offsets.value : []) {
      const expected = attempt(() => node.messageImageTargetAt(text, offset));
      const found = await rust.ask({ text, offset });
      if (!expected.ok) {
        if (found !== null) wider.push(`${brief(text)} image at ${offset}: Node fails, Rust ${JSON.stringify(found)}`);
        continue;
      }
      if (found !== null && found !== expected.value) wider.push(`${brief(text)} image at ${offset}: Rust ${JSON.stringify(found)}, Node ${JSON.stringify(expected.value)}`);
      if (found === null && expected.value !== null && !tooLarge) narrower.push(`${brief(text)} image at ${offset}: Rust none, Node ${JSON.stringify(expected.value)}`);
    }
    const tags = attempt(() => node.standaloneHtml(text));
    const html = await rust.ask({ text, html: true });
    if (html !== null && (!tags.ok || JSON.stringify(html) !== JSON.stringify(tags.value))) {
      other.push(`${brief(text)} standalone HTML: Rust ${JSON.stringify(html)}, Node ${tags.ok ? JSON.stringify(tags.value) : "fails"}`);
    }
    const closed = attempt(() => node.closeUnfinishedCodeFence(text));
    const fence = await rust.ask({ text, fence: true });
    if (closed.ok ? !tooLarge && fence !== closed.value : fence !== null) other.push(`${brief(text)} fence: Rust ${brief(String(fence))}`);
  }
  assert.ok(nodeFailed <= BROKEN.length * 2, `pinned Node failed on ${nodeFailed} readings, more than the broken cases`);
  assert.ok(compared >= corpus.length, `only ${compared} comparisons ran`);
  assert.deepEqual(wider, [], `Rust grants links pinned Node does not:\n${wider.join("\n")}`);
  assert.deepEqual(other, [], `Rust reads differently from pinned Node:\n${other.join("\n")}`);
  assert.deepEqual(narrower, [], `Rust misses links pinned Node finds:\n${narrower.join("\n")}`);
});

test("text over the Rust limits is refused, never read in part", { timeout: 60_000 }, async (t) => {
  const rust = await rustReader();
  t.after(() => rust.close());
  const large = "[a](x.md) " + "y".repeat(MAX_TEXT_BYTES);
  assert.equal(await rust.ask({ text: large, plainPaths: true }), null);
  assert.equal(await rust.ask({ text: large, offset: 0 }), null);
  assert.equal(await rust.ask({ text: large, html: true }), null);
  assert.equal(await rust.ask({ text: "```\n" + large, fence: true }), null);
  const dense = "*a* x\n".repeat(3000) + "[a](x.md)";
  assert.equal(affordable(dense), false);
  assert.equal(await rust.ask({ text: dense, plainPaths: true }), null);
  const deep = ">".repeat(MAX_LINE_PREFIX + 1) + " [a](x.md)";
  assert.equal(await rust.ask({ text: deep, plainPaths: true }), null);
  const parted = ("*a* x\n".repeat(300) + "\n").repeat(10) + "[a](x.md)";
  assert.deepEqual(await rust.ask({ text: parted, plainPaths: true }), ["x.md"]);
});
