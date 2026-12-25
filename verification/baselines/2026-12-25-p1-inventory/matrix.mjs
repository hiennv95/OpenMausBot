// Usage: node matrix.mjs <repo> ; prints JSON matrix of Node pinned contracts vs Rust source mentions.
import { execFileSync } from "node:child_process";
import { readFileSync, readdirSync, statSync } from "node:fs";
import { join, relative } from "node:path";
const repo = process.argv[2];
const git = (...a) => execFileSync("git", a, { cwd: repo, encoding: "utf8", maxBuffer: 1 << 28 });
const rev = readFileSync(join(repo, "verification/upstream.lock"), "utf8").trim();
const features = JSON.parse(readFileSync(join(repo, "verification/upstream-features.json"), "utf8"));
const rustRoot = join(repo, "backend/rust");
const files = [];
(function walk(d) { for (const e of readdirSync(d)) { if (e === "target" || e === "fuzz" && false) continue; const p = join(d, e); const s = statSync(p);
  if (s.isDirectory()) walk(p); else if (/\.(rs|json|toml)$/.test(e)) files.push(p); } })(join(rustRoot, "src"));
const rust = files.map((p) => ({ path: relative(repo, p), lines: readFileSync(p, "utf8").split("\n") }));
function find(needle) {
  for (const f of rust) for (let i = 0; i < f.lines.length; i++) if (f.lines[i].includes(needle)) return `${f.path}:${i + 1}`;
  return null;
}
function nodeRoutes(path) {
  const src = git("show", `${rev}:${path}`);
  const out = new Map();
  const lines = src.split("\n");
  lines.forEach((l, i) => {
    for (const m of l.matchAll(/["'`](\/api\/[A-Za-z0-9_\-/.:${}]*)/g)) add(m[1], i);
    for (const m of l.matchAll(/\/\^\\\/api((?:\\\/[A-Za-z0-9_-]+)+)/g)) add("/api" + m[1].replaceAll("\\/", "/"), i);
  });
  function add(r, i) { r = r.replace(/\$\{.*$/, "").replace(/\/:.*$/, "").replace(/\/$/, ""); if (r.split("/").length < 3) return; if (!out.has(r)) out.set(r, `${path}:${i + 1}`); }
  return out;
}
const mainLines = readFileSync(join(rustRoot, "src/main.rs"), "utf8").split("\n");
const result = [];
for (const f of features) {
  const routes = new Map();
  for (const s of f.sources) if (/\.(ts|tsx|mjs)$/.test(s)) for (const [r, at] of nodeRoutes(s)) if (!routes.has(r)) routes.set(r, at);
  const row = { id: f.id, disposition: f.disposition, routes: [], env: [], durable: [], commands: [], tools: [], bridge: f.contracts?.desktopBridgeNamespaces ?? [], config: [] };
  for (const [r, at] of routes) {
    let hit = find(`"${r}"`) ?? find(`${r}/`) ?? find(r), used = r;
    if (!hit) { const segs = r.split("/"); while (!hit && segs.length > 4) { segs.pop(); used = segs.join("/"); hit = find(`"${used}`); } }
    const generic = ["/api/bots","/api/threads","/api/internal","/api/desktop","/api/groups"].includes(r) ? "generic" : undefined;
    row.routes.push({ route: r, node: at, rust: hit, matchedOn: hit && used !== r ? used : undefined, generic });
  }
  for (const v of f.contracts?.environment ?? []) row.env.push({ name: v, rust: find(`"${v}"`) ?? find(v) });
  for (const v of f.contracts?.durableFiles ?? []) row.durable.push({ name: v, rust: find(`"${v}"`) ?? find(`"${v}/`) ?? find(`${v}`) });
  for (const v of [...(f.contracts?.serverCommands ?? []), ...(f.contracts?.headlessCommands ?? [])]) {
    const i = mainLines.findIndex((l) => l.includes(`OsStr::new("${v}")`) || l.includes(`Some("${v}")`));
    row.commands.push({ name: v, rust: i < 0 ? null : `backend/rust/src/main.rs:${i + 1}` });
  }
  for (const v of f.contracts?.mcpStdioTools ?? []) row.tools.push({ name: v, rust: find(`"${v}"`) });
  for (const v of f.contracts?.configFields ?? []) row.config.push({ name: v, rust: find(`"${v.split(".")[1]}"`) ?? find(v.split(".")[1]) });
  result.push(row);
}
console.log(JSON.stringify({ rev, result }, null, 1));
