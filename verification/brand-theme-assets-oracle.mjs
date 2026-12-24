import assert from "node:assert/strict";
import { mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { importUpstream } from "./upstream-source.mjs";

const { json, readBody } = await importUpstream("server/harness/http.ts");
const { dispatchRoutes } = await importUpstream("server/routes/table.ts");
const { createThemeRoutes } = await importUpstream("server/themes/routes.ts");
const { createThemeStore } = await importUpstream("server/themes/store.ts");
const { loadBrand } = await importUpstream("server/brand.ts");

const BRANDS = [
  ["missing", null],
  ["valid", { name: "Acme", tagline: "Hi", accent: "#C2510A", logo: "https://example.test/l.png", supportUrl: "https://example.test/help", favicon: "data:image/png;base64,AA" }],
  ["no name", { tagline: "x" }],
  ["blank name", { name: "   " }],
  ["long name", { name: "n".repeat(41) }],
  ["name a number", { name: 5 }],
  ["long tagline", { name: "A", tagline: "t".repeat(121) }],
  ["bad accent", { name: "A", accent: "#abc" }],
  ["long logo", { name: "A", logo: `data:image/png;base64,${"a".repeat(300_000)}` }],
  ["http logo", { name: "A", logo: "http://example.test/l.png" }],
  ["support not a url", { name: "A", supportUrl: "help" }],
  ["support http", { name: "A", supportUrl: "http://example.test" }],
  ["favicon file", { name: "A", favicon: "file:///x.png" }],
  ["unknown key", { name: "A", colour: "red" }],
  ["two unknown keys", { name: "A", a: 1, b: 2 }],
  ["an array", [1]],
];

const b64 = (bytes) => Buffer.from(bytes).toString("base64");
const PNG = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3];
const SVG = Buffer.from("\uFEFF  <?xml version=\"1.0\"?><!-- made --><!DOCTYPE svg><svg xmlns=\"http://www.w3.org/2000/svg\"></svg>");
const WOFF2 = Buffer.from("wOF2rest");
const AVIF = Buffer.concat([Buffer.from([0, 0, 0, 24]), Buffer.from("ftypmif1"), Buffer.from([0, 0, 0, 0]), Buffer.from("mif1avif")]);
const theme = { name: "Pictures", css: "a { background: url(\"/api/theme-assets/source/bg.png\") }" };
const exported = (assets, id = "source") => ({ mausbotTheme: 1, id, theme, assets });
const CALLS = [
  ["import with files", "POST", "/api/themes/import", exported({ "bg.png": `data:image/png;base64,${b64(PNG)}`, "mark.svg": `data:image/svg+xml;base64,${b64(SVG)}`, "font.woff2": `data:font/woff2;base64,${b64(WOFF2)}`, "photo.avif": `data:image/avif;base64,${b64(AVIF)}` })],
  ["list", "GET", "/api/themes"],
  ["read the imported theme", "GET", "/api/themes/source"],
  ["export with files", "GET", "/api/themes/source/export"],
  ["serve a picture", "GET", "/api/theme-assets/source/bg.png"],
  ["serve an svg", "GET", "/api/theme-assets/source/mark.svg"],
  ["head a font", "HEAD", "/api/theme-assets/source/font.woff2"],
  ["serve a missing file", "GET", "/api/theme-assets/source/none.png"],
  ["serve from a missing theme", "GET", "/api/theme-assets/nope/bg.png"],
  ["serve a reserved id", "GET", "/api/theme-assets/history/bg.png"],
  ["duplicate keeps the files", "POST", "/api/themes/source/duplicate", { name: "Copy" }],
  ["serve the copy's file", "GET", "/api/theme-assets/copy/bg.png"],
  ["import: wrong kind", "POST", "/api/themes/import", exported({ "bg.png": `data:image/png;base64,${b64(Buffer.from("GIF89a"))}` }, "wrong")],
  ["import: empty file", "POST", "/api/themes/import", exported({ "bg.png": "data:image/png;base64,=" }, "empty")],
  ["import: svg that is not", "POST", "/api/themes/import", exported({ "x.svg": `data:image/svg+xml;base64,${b64(Buffer.from("<html></html>"))}` }, "notsvg")],
  ["import: upper-case name", "POST", "/api/themes/import", exported({ "BG.png": `data:image/png;base64,${b64(PNG)}` }, "upper")],
  ["import: not a data address", "POST", "/api/themes/import", exported({ "bg.png": "https://example.test/bg.png" }, "remote")],
  ["import: unpadded", "POST", "/api/themes/import", exported({ "bg.png": `data:image/png;base64,${b64(PNG).replace(/=+$/, "")}` }, "unpadded")],
  ["list after refusals", "GET", "/api/themes"],
  ["delete the copy", "DELETE", "/api/themes/copy"],
  ["the copy's file is gone", "GET", "/api/theme-assets/copy/bg.png"],
];

const root = await realpath(await mkdtemp(join(tmpdir(), "omb-brand-assets-oracle-")));
let server;
try {
  const brands = [];
  for (const [label, value] of BRANDS) {
    const file = join(root, `brand-${brands.length}.json`);
    if (value !== null) await writeFile(file, JSON.stringify(value));
    const status = loadBrand({ file, isEntitled: () => false });
    brands.push({ label, ...(value === null ? {} : { content: JSON.stringify(value) }), status: JSON.parse(JSON.stringify(status).replaceAll(file, "<file>")) });
  }
  const store = createThemeStore({ dataDir: root });
  const routes = [createThemeRoutes({ store, changed: () => {}, person: () => "owner" })];
  server = createServer(async (req, res) => {
    const url = new URL(req.url, "http://localhost");
    try {
      const handled = await dispatchRoutes(routes, { req, res, url, path: url.pathname, method: req.method, auth: { kind: "loopback", scopes: ["admin"] }, json, readBody });
      if (!handled) json(res, 404, { error: "passed on" });
    } catch (error) {
      json(res, 500, { error: String(error) });
    }
  });
  await new Promise((ready) => server.listen(0, "127.0.0.1", ready));
  const outcomes = [];
  for (const [label, method, path, body] of CALLS) {
    const sent = body === undefined ? undefined : JSON.stringify(body);
    const response = await fetch(`http://127.0.0.1:${server.address().port}${path}`, { method, body: sent });
    const type = response.headers.get("content-type") ?? "";
    const headers = Object.fromEntries(["content-type", "content-length", "cache-control", "x-content-type-options", "content-security-policy", "cross-origin-resource-policy"].map((name) => [name, response.headers.get(name)]));
    const etag = response.headers.get("etag");
    let answer;
    if (type.startsWith("application/json")) answer = await response.json();
    else answer = { base64: Buffer.from(await response.arrayBuffer()).toString("base64") };
    let revalidated = null;
    if (etag) revalidated = (await fetch(`http://127.0.0.1:${server.address().port}${path}`, { method, headers: { "if-none-match": etag } })).status;
    outcomes.push({ label, method, path, ...(sent === undefined ? {} : { sent }), status: response.status, headers, etag: etag !== null, revalidated, answer });
  }
  assert.deepEqual(outcomes.filter(({ status }) => status >= 500), []);
  process.stdout.write(JSON.stringify({ reference: "verification/upstream.lock", brands, outcomes }, null, 1) + "\n");
} finally {
  server?.close();
  await rm(root, { recursive: true, force: true });
}
