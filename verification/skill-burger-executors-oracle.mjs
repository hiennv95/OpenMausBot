// Run: OMB_DATA_DIR=$(mktemp -d) node verification/with-upstream.mjs node --experimental-strip-types verification/skill-burger-executors-oracle.mjs
// A saved step's file and page executors as pinned Node's createExecutors runs them: where a file step may write inside
// the conversation's folder (links, device names, streams, escapes) and what a page step asks the bot's browser or cloud
// computer route and says back.
import assert from "node:assert/strict";
import { lstatSync, mkdirSync, readdirSync, readFileSync, readlinkSync, realpathSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { importUpstream } from "./upstream-source.mjs";

const given = process.env.OMB_DATA_DIR;
assert.ok(given, "set OMB_DATA_DIR to an empty temporary folder before the process starts");
const DATA = realpathSync(given);
const hide = (text) => text.split(DATA).join("<DATA>").split(given).join("<DATA>");

const { createExecutors } = await importUpstream("server/skill-burger/executors.ts");

const cwd = join(DATA, "conversation");
mkdirSync(join(cwd, "existing"), { recursive: true });
mkdirSync(join(DATA, "outside"), { recursive: true });
writeFileSync(join(DATA, "outside", "secret.txt"), "outside\n");
symlinkSync(join(DATA, "outside"), join(cwd, "link-dir"));
symlinkSync(join(DATA, "outside", "secret.txt"), join(cwd, "link-file.txt"));
symlinkSync("../outside", join(cwd, "existing", "up"));
writeFileSync(join(cwd, "old.txt"), "old text that is longer\n");

const tree = () => {
  const out = [];
  const walk = (dir) => {
    for (const name of readdirSync(dir).sort()) {
      const full = join(dir, name);
      const info = lstatSync(full);
      const path = full.replace(DATA, "<DATA>");
      if (info.isSymbolicLink()) out.push({ path, kind: "link", target: hide(readlinkSync(full)) });
      else if (info.isDirectory()) { out.push({ path, kind: "dir" }); walk(full); }
      else out.push({ path, kind: "file", text: readFileSync(full, "utf8") });
    }
  };
  walk(DATA);
  return out;
};
const fixture = tree();

let answers = [];
const calls = [];
const internal = async (kind, path, body) => {
  const { id: _id, ...frame } = body ?? {};
  calls.push({ kind, path, body: frame });
  return answers.shift();
};
const exec = createExecutors({ botId: "bot-a", cwd: join(given, "conversation"), internal });
const signal = new AbortController().signal;

const FILES = [
  ["report.txt", "a report\n"],
  ["sub/dir/notes.md", "nested\n"],
  ["old.txt", "new\n"],
  ["sub/../flat.txt", "flat\n"],
  ["./dot.txt", "dot\n"],
  [`${cwd}/absolute-inside.txt`, "absolute inside\n"],
  [`${given}/conversation/given-inside.txt`, "given inside\n"],
  [`${given}/outside/x.txt`, "outside\n"],
  ["../escape.txt", "escape\n"],
  ["/tmp/omb-escape.txt", "escape\n"],
  ["", "empty\n"],
  [".", "dot\n"],
  ["sub/..", "up\n"],
  ["link-dir/x.txt", "through a link\n"],
  ["link-dir/new/x.txt", "through a link, new folder\n"],
  ["link-file.txt", "over a link\n"],
  ["existing/up/x.txt", "through a relative link\n"],
  ["NUL", "device\n"],
  ["con.txt", "device\n"],
  ["dir/COM1.log", "device\n"],
  ["report.txt:notes", "stream\n"],
  ["a<b.txt", "bad\n"],
  ["trail.", "bad\n"],
  ["trail /x.txt", "bad\n"],
  ["tab\tname.txt", "bad\n"],
  [`${"x".repeat(256)}.txt`, "long\n"],
  ["ünïcode/名前.txt", "unicode\n"],
  [".hidden/file.txt", "hidden\n"],
];
const steps = [];
for (const [path, content] of FILES) {
  const result = await exec.file({ path, content, signal });
  steps.push({ op: "file", path: path.split(DATA).join("<DATA>").split(given).join("<GIVEN>"), content, result: JSON.parse(hide(JSON.stringify(result))), tree: tree() });
}

const BROWSER = [
  ["bot", { ok: true, body: { jsonrpc: "2.0", result: { content: [{ type: "text", text: "Opened" }, { type: "image" }, { type: "text", text: "Example" }] } } }],
  ["bot", { ok: true, body: { result: { isError: true, content: [{ type: "text", text: "blocked site" }] } } }],
  ["bot", { ok: true, body: { result: { isError: true, content: [] } } }],
  ["bot", { ok: true, body: { error: { message: "no browser session" } } }],
  ["bot", { ok: true, body: { error: { code: 1 } } }],
  ["bot", { ok: true, body: {} }],
  ["bot", { ok: false, status: 403, body: { error: "browser is not enabled for this turn" } }],
  ["bot", { ok: false, status: 500, body: {} }],
  ["bot", { ok: false, status: 500, body: { error: 7 } }],
  ["bot", { ok: false, status: 500, body: { error: { nested: true } } }],
  ["vm", { ok: true, body: { result: { content: [{ type: "text", text: "opened on the cloud computer" }] } } }],
  ["vm", { ok: false, status: 409, body: {} }],
  ["vm", { ok: false, status: 409, body: { error: "no cloud computer" } }],
];
for (const [where, answer] of BROWSER) {
  answers = [answer];
  calls.length = 0;
  const result = await exec.browser({ url: "https://example.com/page?q=1", where, signal });
  steps.push({ op: "browser", where, answer, calls: [...calls], result });
}
process.stdout.write(`${JSON.stringify({ upstream: "pinned", fixture, steps }, null, 1)}\n`);
process.exit(0);
