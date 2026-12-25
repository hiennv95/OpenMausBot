import { readFileSync, readdirSync, statSync, existsSync } from "node:fs";
import { join } from "node:path";
const repo = process.argv[2];
const lines = readFileSync(join(repo, "verification/deviation-registry.md"), "utf8").split("\n");
const closed = /^(Fixed|Verified|Closed|Match|Intended|Deliberate)/;
function summarize(dir) {
  const full = join(repo, dir);
  if (!existsSync(full)) return "MISSING";
  const files = statSync(full).isDirectory() ? readdirSync(full).filter(f => f.endsWith(".log")).map(f => join(full, f)) : [full];
  const res = [];
  for (const f of files) {
    const t = readFileSync(f, "utf8");
    const pass = [...t.matchAll(/^ℹ pass (\d+)$/gm)].map(m=>+m[1]).reduce((a,b)=>a+b,0);
    const fail = [...t.matchAll(/^ℹ fail (\d+)$/gm)].map(m=>+m[1]).reduce((a,b)=>a+b,0);
    const cargo = [...t.matchAll(/test result: (ok|FAILED)\. (\d+) passed; (\d+) failed/g)];
    const cp = cargo.reduce((a,m)=>a+ +m[2],0), cf = cargo.reduce((a,m)=>a+ +m[3],0);
    if (pass||fail||cp||cf) res.push(`${f.split("/").pop()}: node ${pass}/${fail} cargo ${cp}/${cf}`);
  }
  return res.join("; ") || "(no test summary lines)";
}
lines.forEach((line, i) => {
  if (!line.startsWith("| ") || line.startsWith("| Item") || line.startsWith("| ---")) return;
  const cells = line.split(" | "); if (cells.length < 5) return;
  const type = cells[1]; if (closed.test(type)) return;
  const dirs = [...new Set([...line.matchAll(/verification\/baselines\/(\d{4}-\d\d-\d\d-[^/`\s]+)/g)].map(m => m[1]))].sort();
  const latest = dirs.at(-1);
  console.log(`${i+1} | ${type.slice(0,28)} | ${cells[0].slice(2,70)} | latest: ${latest ?? "none"} | ${latest ? summarize("verification/baselines/" + latest) : ""}`);
});
