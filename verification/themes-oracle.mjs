import assert from "node:assert/strict";
import { mkdtemp, readdir, readFile, realpath, rm } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { importUpstream } from "./upstream-source.mjs";

const { json, readBody } = await importUpstream("server/harness/http.ts");
const { dispatchRoutes } = await importUpstream("server/routes/table.ts");
const { createThemeRoutes } = await importUpstream("server/themes/routes.ts");
const { createThemeStore } = await importUpstream("server/themes/store.ts");

const ocean = { name: "  Ocean  ", canvas: " #0a2540 ", accent: "#00D4FF", colors: { ink: "#ffffff", "bubble-user": "color-mix(in srgb, #00d4ff 40%, #0a2540)" }, font: "\"Inter Variable\", serif" };
const forest = { name: "Forest", skin: "meadow", light: { canvas: "#f4f8f1", colors: { accent: "#2f6b3a" } }, dark: { canvas: "#0f1a12" }, css: "[data-look=\"chat\"] { border-radius: 12px; background: url(\"/api/theme-assets/forest/leaf.png\") }" };
const put = (id, theme) => ["PUT", `/api/themes/${id}`, { theme }];
/** [label, method, path, body]; a string body is sent as it is. */
const CALLS = [
  ["active: none yet", "GET", "/api/themes/active"],
  ["list: empty", "GET", "/api/themes"],
  ["history: empty", "GET", "/api/themes/history"],
  ["save ocean", ...put("ocean", ocean)],
  ["read ocean, trimmed", "GET", "/api/themes/ocean"],
  ["wear ocean", "PUT", "/api/themes/active", { id: "ocean" }],
  ["active: ocean", "GET", "/api/themes/active"],
  ["save forest", ...put("forest", forest)],
  ["edit ocean while worn", ...put("ocean", { ...ocean, accent: "#ff8800" })],
  ["save ocean unchanged", ...put("ocean", { ...ocean, accent: "#ff8800" })],
  ["wear forest with a skin", "PUT", "/api/themes/active", { id: "forest", skin: "lagoon" }],
  ["wear the same again", "PUT", "/api/themes/active", { id: "forest", skin: "lagoon" }],
  ["skin only", "PUT", "/api/themes/active", { id: null, skin: "dusk" }],
  ["back to system", "PUT", "/api/themes/active", { id: null, skin: "system" }],
  ["wear missing", "PUT", "/api/themes/active", { id: "nope" }],
  ["wear: bad id", "PUT", "/api/themes/active", { id: "Bad Id" }],
  ["wear: unknown key", "PUT", "/api/themes/active", { id: null, extra: 1 }],
  ["wear: bad skin", "PUT", "/api/themes/active", { id: null, skin: "neon" }],
  ["active: wrong method", "POST", "/api/themes/active", {}],
  ["list: two", "GET", "/api/themes"],
  ["history", "GET", "/api/themes/history"],
  ["undo to after the first edit", "POST", "/api/themes/history", { index: 6 }],
  ["active after undo", "GET", "/api/themes/active"],
  ["ocean after undo", "GET", "/api/themes/ocean"],
  ["history after undo", "GET", "/api/themes/history"],
  ["redo", "POST", "/api/themes/history", { index: 2 }],
  ["ocean after redo", "GET", "/api/themes/ocean"],
  ["undo to now", "POST", "/api/themes/history", { index: 1 }],
  ["undo: index past the end", "POST", "/api/themes/history", { index: 99 }],
  ["undo: zero", "POST", "/api/themes/history", { index: 0 }],
  ["undo: text", "POST", "/api/themes/history", { index: "1" }],
  ["history: wrong method", "PUT", "/api/themes/history", {}],
  ["rename forest", "PATCH", "/api/themes/forest", { name: " Deep Forest " }],
  ["rename: empty", "PATCH", "/api/themes/forest", { name: "  " }],
  ["rename missing", "PATCH", "/api/themes/nope", { name: "X" }],
  ["duplicate forest", "POST", "/api/themes/forest/duplicate", { name: "Forest Copy" }],
  ["duplicate again", "POST", "/api/themes/forest/duplicate", { name: "Forest Copy" }],
  ["duplicate: reserved name", "POST", "/api/themes/forest/duplicate", { name: "History" }],
  ["duplicate missing", "POST", "/api/themes/nope/duplicate", { name: "X" }],
  ["duplicate: no name", "POST", "/api/themes/forest/duplicate", {}],
  ["read the copy", "GET", "/api/themes/forest-copy"],
  ["export forest", "GET", "/api/themes/forest/export"],
  ["export missing", "GET", "/api/themes/nope/export"],
  ["export: wrong method", "POST", "/api/themes/forest/export", {}],
  ["import", "POST", "/api/themes/import", { mausbotTheme: 1, id: "forest", theme: { ...forest, name: "Imported" } }],
  ["import without id", "POST", "/api/themes/import", { mausbotTheme: 1, theme: { name: "Ünïcode Look!" } }],
  ["import: wrong version", "POST", "/api/themes/import", { mausbotTheme: 2, theme: { name: "X" } }],
  ["read import", "GET", "/api/themes/forest-2"],
  ["save: bad hex", ...put("bad", { name: "Bad", canvas: "blue" })],
  ["save: colour names a file", ...put("bad", { name: "Bad", colors: { ink: "url(x)" } })],
  ["save: @import", ...put("bad", { name: "Bad", css: "@import 'x.css';" })],
  ["save: escape", ...put("bad", { name: "Bad", css: "a { color: \\72 ed }" })],
  ["save: image-set", ...put("bad", { name: "Bad", css: "a { background: image-set('x.png' 1x) }" })],
  ["save: remote url", ...put("bad", { name: "Bad", css: "a { background: url(https://example.com/x.png) }" })],
  ["save: unreadable url", ...put("bad", { name: "Bad", css: "a { background: url(\"x }" })],
  ["save: data url and comment", ...put("ok-css", { name: "Ok", css: "/* url(https://x) @import */ a { background: url(data:image/png;base64,AAAA) } b { content: \"\\\\ @import\" }" })],
  ["save: reserved id", ...put("history", { name: "X" })],
  ["save: id route word none", ...put("none", { name: "X" })],
  ["save: bad font", ...put("bad", { name: "Bad", font: "Inter; color: red" })],
  ["save: font too long", ...put("bad", { name: "Bad", font: "a".repeat(301) })],
  ["save: name too long", ...put("bad", { name: "n".repeat(61) })],
  ["save: no theme", "PUT", "/api/themes/bad", {}],
  ["read: invalid id", "GET", "/api/themes/Bad"],
  ["read: missing", "GET", "/api/themes/nope"],
  ["no such route", "GET", "/api/themes/a/b"],
  ["theme: wrong method", "POST", "/api/themes/forest", {}],
  ["delete the worn theme", "DELETE", "/api/themes/forest"],
  ["active after delete", "GET", "/api/themes/active"],
  ["history after delete", "GET", "/api/themes/history"],
  ["undo the delete", "POST", "/api/themes/history", { index: 2 }],
  ["forest is back", "GET", "/api/themes/forest"],
  ["active after undoing the delete", "GET", "/api/themes/active"],
  ["delete a theme not worn", "DELETE", "/api/themes/forest-copy"],
  ["delete missing", "DELETE", "/api/themes/nope"],
  ["list at the end", "GET", "/api/themes"],
  ["history at the end", "GET", "/api/themes/history"],
];

const SIGNED_OUT = [["signed out: active", "GET", "/api/themes/active"], ["signed out: save", ...put("x", { name: "X" })]];

const root = await realpath(await mkdtemp(join(tmpdir(), "omb-themes-oracle-")));
let server;
try {
  const store = createThemeStore({ dataDir: root });
  const frames = [];
  const routes = [createThemeRoutes({ store, changed: (person, skin) => frames.push({ person, ...(skin ? { skin } : {}) }), person: (auth) => (auth.scopes.includes("admin") ? "owner" : null) })];
  server = createServer(async (req, res) => {
    const url = new URL(req.url, "http://localhost");
    const scopes = req.headers["x-signed-out"] ? [] : ["admin"];
    try {
      const handled = await dispatchRoutes(routes, { req, res, url, path: url.pathname, method: req.method, auth: { kind: "loopback", scopes }, json, readBody });
      if (!handled) json(res, 404, { error: "passed on" });
    } catch (error) {
      json(res, 500, { error: String(error) });
    }
  });
  await new Promise((ready) => server.listen(0, "127.0.0.1", ready));
  const send = async ([label, method, path, body], headers = {}) => {
    const before = frames.length;
    const sent = body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body);
    const response = await fetch(`http://127.0.0.1:${server.address().port}${path}`, { method, headers, ...(sent === undefined ? {} : { body: sent }) });
    return { label, method, path, ...(sent === undefined ? {} : { sent }), status: response.status, answer: await response.json(), frames: frames.slice(before) };
  };
  const outcomes = [];
  for (const call of CALLS) outcomes.push(await send(call));
  const signedOut = [];
  for (const call of SIGNED_OUT) signedOut.push(await send(call, { "x-signed-out": "1" }));
  assert.deepEqual(outcomes.filter(({ status }) => status === 500), []);
  const home = join(root, "themes", "owner");
  const stored = {};
  for (const entry of (await readdir(home, { withFileTypes: true })).sort((a, b) => a.name.localeCompare(b.name))) {
    stored[entry.name] = entry.isDirectory() ? JSON.parse(await readFile(join(home, entry.name, "theme.json"), "utf8")) : JSON.parse(await readFile(join(home, entry.name), "utf8"));
  }
  process.stdout.write(JSON.stringify({ reference: "verification/upstream.lock", outcomes, signedOut, stored }, null, 1) + "\n");
} finally {
  server?.close();
  await rm(root, { recursive: true, force: true });
}
