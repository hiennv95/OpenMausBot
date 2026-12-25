import { readFileSync, existsSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { join } from "node:path";
const repo = process.argv[2];
const text = readFileSync(join(repo, "verification/deviation-registry.md"), "utf8").split("\n");
const grep = (s) => { try { return execFileSync("git", ["grep", "-n", "-F", "-e", s, "HEAD", "--", "backend/rust", "verification", "electron", ":!verification/deviation-registry.md", ":!verification/upstream-features.json", ":!verification/baselines", ":!verification/inventory-audit.md"], { cwd: repo, encoding: "utf8", maxBuffer: 1<<26 }).split("\n")[0].replace(/^HEAD:/, ""); } catch { return null; } };
const out = [];
text.forEach((line, i) => {
  if (!line.startsWith("| ") || line.startsWith("| Item") || line.startsWith("| ---")) return;
  const cells = line.split(" | ");
  if (cells.length < 5) return;
  const item = cells[0].slice(2), type = cells[1], pin = cells[3], note = cells.slice(4).join(" | ");
  const names = [...pin.matchAll(/`([^`]+)`/g)].map((m) => m[1]);
  const tests = names.map((n) => {
    const p = n.replace(/:\d+(,\d+)*$/, "").replace(/\{[^}]*\}.*$/, "").replace(/\*$/, "");
    if (/^(verification|backend|electron|src|docs)\//.test(n)) return { name: n, at: (existsSync(join(repo, p)) || existsSync(join(repo, p.replace(/[^/]*$/, "")))) ? p : null, kind: "path" };
    for (const c of [`backend/rust/tests/differential/${p}.test.mjs`, `backend/rust/tests/${p}.rs`, `verification/${p}.test.mjs`, `backend/rust/tests/differential/${p}`]) if (existsSync(join(repo, c))) return { name: n, at: c, kind: "file" };
    if (n.endsWith("*")) { try { const l = execFileSync("git", ["ls-files", `backend/rust/tests/differential/${p}*`], { cwd: repo, encoding: "utf8" }).trim(); if (l) return { name: n, at: l.split("\n")[0], kind: "file" }; } catch {} }
    const core = n.replace(/\{[^}]*\}/g, "\u0000").split("\u0000").map(s => s.replace(/\.\.\..*$/, "").trim()).filter(s => s.length > 6).sort((a,b)=>b.length-a.length)[0] ?? n;
    return { name: n, at: grep(core.replace(/^\.\.\. ?/, "")) , kind: "name" };
  });
  const logs = [...note.matchAll(/`(verification\/baselines\/[^`]+?)`/g)].map((m) => m[1]);
  const missingLogs = logs.filter((l) => !existsSync(join(repo, l.replace(/:\d+(,\d+)*$/, ""))));
  out.push({ line: i + 1, item: item.slice(0, 90), type, tests, logs: logs.length, missingLogs });
});
console.log(JSON.stringify(out, null, 1));
