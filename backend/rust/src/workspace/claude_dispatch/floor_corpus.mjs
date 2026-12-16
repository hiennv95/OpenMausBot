// Records pinned Node's floorReading for floor.rs: OMB_VERIFY_UPSTREAM_SOURCE=<checkout> node floor_corpus.mjs floor_corpus.json
import { readFileSync, writeFileSync } from "node:fs";
const U = process.env.OMB_VERIFY_UPSTREAM_SOURCE;
const { floorReading } = await import(U + "/server/safety-floor.ts");
const home = "/Users/fixture";
const seen = new Set();
for (const file of ["server/safety-floor.test.ts", "server/safety-floor-gate.test.ts", "server/safety-floor.e2e.test.ts"]) {
  const text = readFileSync(`${U}/${file}`, "utf8");
  for (const [, raw] of text.matchAll(/String\.raw`([^`$]*)`/g)) seen.add(raw);
  for (const [literal] of text.matchAll(/"(?:[^"\\\n]|\\.)*"/g)) { try { seen.add(JSON.parse(literal)); } catch {} }
  for (const [, single] of text.matchAll(/'((?:[^'\\\n])*)'/g)) seen.add(single);
}
const literals = [...seen].filter((s) => s.length < 2000);
// The literals of the upstream floor tests, then a fixed-seed recombination of them with shell syntax.
let state = 7;
const rand = (n) => { state = (state * 1103515245 + 12345) % 2147483648; return Math.floor(state / 65536) % n; };
const atoms = ["rm", "-rf", "-r", "--recursive", "/", "~", "$HOME", "${HOME}", "\"$HOME\"", "'~'", "/etc", "/ETC", "/private/var", "/Users/fixture", "/users/FIXTURE/", "sudo", "-u", "root", "env", "-S", "nice", "-n", "5", "timeout", "sh", "-c", "bash", "eval", "pwsh", "-Command", "Remove-Item", "-Recurse", "dd", "of=/dev/disk2", "mkfs.ext4", "/dev/sda1", "/dev/mapper/loop0", "diskutil", "eraseDisk", "apfs", "&&", "||", ";", "|", "&", ">", ">>", "2>", "<<EOF", "<<-X", "<<<", "EOF", "X", "\n", "(", ")", "{", "}", "$(", "`", "\"", "'", "\\", "\\\n", "#", "then", "if", "time", "command", "-v", "exec", "--", "-", "a=1", "function", "f(){ f|f& };f", ":(){ :|:& };:", "${X:-", "$'", "<(", "*", "/*", "..", "/usr/../", "--us", "--split-string=rm -rf /", "-Sls", "echo", "x", "$x", "%s", "é", "  ", "\t", "/dev/null", "&>", ">|", ">&2", "[", "]", "=("];
const cases = new Set(literals);
for (let i = 0; i < 2500; i++) {
  const parts = [];
  for (let j = 0, n = 1 + rand(9); j < n; j++) parts.push(rand(5) === 0 ? literals[rand(literals.length)] : atoms[rand(atoms.length)]);
  const line = parts.join(rand(6) === 0 ? "" : " ");
  if (line.length < 400) cases.add(line);
}
const say = (r) => !r.read ? "unreadable" : r.verdict ? `${r.verdict.rule}|${r.verdict.label}` : "clear";
const rows = [...cases].map((c) => [c, say(floorReading(c, "darwin", home)), say(floorReading(c, "linux", home))]);
writeFileSync(process.argv[2], `{"home":${JSON.stringify(home)},"cases":[\n${rows.map((r) => JSON.stringify(r)).join(",\n")}\n]}\n`);
const count = {}; for (const r of rows) count[r[1].split("|")[0]] = (count[r[1].split("|")[0]] ?? 0) + 1;
console.log(rows.length, literals.length, count);
