import assert from "node:assert/strict";
import { readFile, writeFile } from "node:fs/promises";
import { importUpstream } from "./upstream-source.mjs";

const { parseTopicHeader } = await importUpstream("server/memory-topics.ts");
const output = process.argv[2];
assert.ok(output, "usage: memory-topic-headers.mjs <fixture.json>");
const headers = [
  ["heading", "# First\n## Second\n\nBody.\n"],
  ["ordinary", "---\ntitle: Trips\ndescription: A long weekend\naliases: [holiday, trip]\n---\nBody.\n"],
  ["nested-brackets", "---\naliases: [[holiday], [[trip]]]\n---\n"],
  ["unbalanced-trailing-brackets", "---\naliases: holiday]]\n---\n"],
  ["fallback-escaping", String.raw`---
title: "A\\\"B\q"
---
`],
  ["blank-repeated-title", "# Heading\n---\ntitle: First\ntitle: \ndescription: Fallback heading\n---\n"],
  ["duplicate-quoted-aliases", "---\naliases: ['it''s', \"holiday\", holiday]\ntags: [holiday, weekend]\n---\n"],
  ["block-list", "---\naliases:\n  - holiday\n\t- trip\ntags:\n - weekend\n---\n"],
  ["title-nonbreaking-space", "---\ntitle: \u00a0Trips\u00a0\naliases: [\u00a0holiday\u00a0]\n---\n"],
  ["nel-heading", "\u0085\n# Heading\nBody.\n"],
  ["nel-key-space", "---\ntitle\u0085: Hidden\naliases: [kept]\n---\n"],
  ["bom-heading", "\ufeff\n# Heading\nBody.\n"],
  ["nel-list-prefix", "---\naliases:\n\u0085- hidden\n---\n"],
  ["embedded-line-separator", "---\ntitle: A\u2028B\naliases: [kept]\n---\n"],
  ["embedded-paragraph-separator", "---\ndescription: A\u2029B\naliases: [kept]\n---\n"],
  ["alias-line-separator", "---\naliases: [one,\u2028two]\n---\n"],
  ["trailing-line-separator", "---\ntitle: Kept\u2028\n---\n"],
  ["embedded-carriage-return", "---\ntitle: A\rB\n---\n"],
  ["repeated-carriage-return", "---\ntitle: Hidden\r\r\r\n---\n"],
  ["crlf", "\r\n# Heading\r\n---\r\ndescription: Longer\r\naliases: [holiday]\r\n---\r\n"],
];
const cases = headers.map(([name, text]) => {
  const header = parseTopicHeader(text);
  return { name, text, about: [header.title, header.description].filter(Boolean).join(" — "), aliases: header.aliases };
});
const revision = (await readFile(new URL("upstream.lock", import.meta.url), "utf8")).trim();
await writeFile(output, JSON.stringify({ revision, cases }, null, 2) + "\n");
console.log(`Captured ${cases.length} pinned Node topic-header cases`);
