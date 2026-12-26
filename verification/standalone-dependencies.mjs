import { readFileSync, readdirSync, statSync } from "node:fs";
import { basename, dirname, join, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";

export const repository = fileURLToPath(new URL("..", import.meta.url));
const posix = (path) => path.split(sep).join("/");

function walk(directory, keep) {
  const found = [];
  for (const name of readdirSync(directory).sort()) {
    const path = join(directory, name);
    if (statSync(path).isDirectory()) found.push(...walk(path, keep));
    else if (keep(path)) found.push(path);
  }
  return found;
}

/** `text` with the inside of every comment, string and char literal blanked; offsets and newlines are kept, and
 * `strings` lists each string literal's offset and contents. */
export function maskRust(text) {
  const out = text.split("");
  const strings = [];
  const blank = (from, to) => {
    for (let i = from; i < to; i += 1) if (out[i] !== "\n") out[i] = " ";
  };
  let i = 0;
  while (i < text.length) {
    const c = text[i];
    const next = text[i + 1];
    if (c === "/" && next === "/") {
      const end = text.indexOf("\n", i);
      const stop = end === -1 ? text.length : end;
      blank(i, stop);
      i = stop;
    } else if (c === "/" && next === "*") {
      let depth = 1;
      let j = i + 2;
      while (j < text.length && depth > 0) {
        if (text[j] === "/" && text[j + 1] === "*") { depth += 1; j += 2; }
        else if (text[j] === "*" && text[j + 1] === "/") { depth -= 1; j += 2; }
        else j += 1;
      }
      blank(i, j);
      i = j;
    } else if ((c === "r" || (c === "b" && next === "r")) && /^b?r#*"/.test(text.slice(i, i + 260)) && !/[A-Za-z0-9_]/.test(text[i - 1] ?? "")) {
      const head = /^b?r(#*)"/.exec(text.slice(i, i + 260));
      const close = `"${head[1]}`;
      const start = i + head[0].length;
      const end = text.indexOf(close, start);
      const stop = end === -1 ? text.length : end;
      strings.push({ offset: start, value: text.slice(start, stop) });
      blank(start, stop);
      i = stop + close.length;
    } else if (c === '"' || (c === "b" && next === '"' && !/[A-Za-z0-9_]/.test(text[i - 1] ?? ""))) {
      const start = i + (c === "b" ? 2 : 1);
      let j = start;
      while (j < text.length && text[j] !== '"') j += text[j] === "\\" ? 2 : 1;
      strings.push({ offset: start, value: text.slice(start, j) });
      blank(start, j);
      i = j + 1;
    } else if (c === "'") {
      const char = /^'(?:\\(?:u\{[0-9a-fA-F]+\}|x[0-9a-fA-F]{2}|.)|[^\\'\n])'/u.exec(text.slice(i, i + 12));
      if (char) {
        blank(i + 1, i + char[0].length - 1);
        i += char[0].length;
      } else i += 1;
    } else i += 1;
  }
  return { masked: out.join(""), strings };
}

const lineStarts = (text) => {
  const starts = [0];
  for (let i = 0; i < text.length; i += 1) if (text[i] === "\n") starts.push(i + 1);
  return starts;
};
const lineOf = (starts, offset) => {
  let low = 0;
  let high = starts.length - 1;
  while (low < high) {
    const mid = (low + high + 1) >> 1;
    if (starts[mid] <= offset) low = mid; else high = mid - 1;
  }
  return low + 1;
};

function matching(masked, open) {
  const pair = { "(": ")", "{": "}", "[": "]" }[masked[open]];
  let depth = 0;
  for (let i = open; i < masked.length; i += 1) {
    if (masked[i] === masked[open]) depth += 1;
    else if (masked[i] === pair && --depth === 0) return i;
  }
  return masked.length - 1;
}

const TEST_ATTRIBUTE = /^#\[\s*(?:test|tokio::test|proptest)\b/;

/** A `cfg` predicate under `facts`: true, false, or null where it depends on the target or an optional feature. */
function cfgValue(predicate, facts) {
  const text = predicate.trim();
  const call = /^(all|any|not)\s*\(([\s\S]*)\)$/.exec(text);
  if (call) {
    const parts = [];
    let depth = 0;
    let from = 0;
    for (let i = 0; i < call[2].length; i += 1) {
      if (call[2][i] === "(") depth += 1;
      else if (call[2][i] === ")") depth -= 1;
      else if (call[2][i] === "," && depth === 0) { parts.push(call[2].slice(from, i)); from = i + 1; }
    }
    parts.push(call[2].slice(from));
    const values = parts.filter((part) => part.trim()).map((part) => cfgValue(part, facts));
    if (call[1] === "not") return values[0] === null ? null : !values[0];
    if (call[1] === "all") return values.includes(false) ? false : values.includes(null) ? null : true;
    return values.includes(true) ? true : values.includes(null) ? null : false;
  }
  const feature = /^feature\s*=\s*"([^"]+)"$/.exec(text);
  if (feature) return feature[1] in facts.features ? facts.features[feature[1]] : null;
  if (text === "test") return facts.test;
  return null;
}

/** "test" or "fixture" when an attribute keeps its item out of the default release build; null otherwise. */
function attributeKind(attribute) {
  if (TEST_ATTRIBUTE.test(attribute)) return "test";
  const cfg = /^#\[\s*cfg\s*\(([\s\S]*)\)\s*\]$/.exec(attribute);
  if (!cfg) return null;
  const release = { test: false, features: { "contract-fixture": false } };
  if (cfgValue(cfg[1], release) !== false) return null;
  return cfgValue(cfg[1], { test: true, features: { "contract-fixture": false } }) === false ? "fixture" : "test";
}

/** The item an attribute at `at` applies to: [start, end) offsets, `end` after its `;` or closing brace. */
function itemAfter(masked, at) {
  let i = at;
  for (;;) {
    while (/\s/.test(masked[i] ?? "")) i += 1;
    if (masked[i] === "#" && masked[i + 1] === "[") i = matching(masked, i + 1) + 1;
    else break;
  }
  for (let j = i; j < masked.length; j += 1) {
    if (masked[j] === ";") return j + 1;
    if (masked[j] === "{") return matching(masked, j) + 1;
  }
  return masked.length;
}

function attributesBefore(masked, at) {
  let start = at;
  for (;;) {
    let i = start - 1;
    while (i >= 0 && /\s/.test(masked[i])) i -= 1;
    if (masked[i] !== "]") return start;
    let depth = 0;
    let j = i;
    for (; j >= 0; j -= 1) {
      if (masked[j] === "]") depth += 1;
      else if (masked[j] === "[" && --depth === 0) break;
    }
    if (masked[j - 1] !== "#") return start;
    start = j - 1;
  }
}

/** Each module file under `src`, how it is compiled ("ship", "test" or "fixture"), and the ranges of it that only
 * tests or the contract fixture compile. Fails on a file no module declaration reaches. */
export function rustModules(src) {
  const files = walk(src, (path) => path.endsWith(".rs"));
  const kind = new Map();
  const queue = [];
  for (const entry of ["lib.rs", "main.rs"]) {
    const path = join(src, entry);
    kind.set(path, "ship");
    queue.push(path);
  }
  const parsed = new Map();
  while (queue.length) {
    const file = queue.shift();
    const text = readFileSync(file, "utf8");
    const { masked, strings } = maskRust(text);
    const excluded = [];
    const own = kind.get(file);
    const attribute = /#\[/g;
    let found;
    while ((found = attribute.exec(masked))) {
      const close = matching(masked, found.index + 1);
      const why = attributeKind(text.slice(found.index, close + 1));
      if (!why) continue;
      const end = itemAfter(masked, found.index);
      if (!/^(?:\s*#\[[^\]]*\])*\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+\w+\s*;$/.test(masked.slice(found.index, end))) excluded.push({ from: found.index, to: end, why });
      attribute.lastIndex = end;
    }
    const declaration = /(?:pub(?:\([^)]*\))?\s+)?\bmod\s+([A-Za-z0-9_]+)\s*([;{])/g;
    const inline = [];
    while ((found = declaration.exec(masked))) {
      while (inline.at(-1)?.end < found.index) inline.pop();
      if (found[2] === "{") {
        inline.push({ name: found[1], end: matching(masked, declaration.lastIndex - 1) });
        continue;
      }
      const attributes = attributesBefore(masked, found.index);
      const block = { masked: masked.slice(attributes, found.index), text: text.slice(attributes, found.index) };
      const child = childFile(file, inline.map((entry) => entry.name), found[1], /#\[path\s*=\s*"([^"]+)"\]/.exec(block.text)?.[1]);
      if (!child || kind.has(child)) continue;
      const gated = [...block.masked.matchAll(/#\[/g)].map((m) => attributeKind(block.text.slice(m.index, matching(block.masked, m.index + 1) + 1))).find(Boolean);
      const inside = excluded.find((range) => found.index >= range.from && found.index < range.to);
      kind.set(child, own !== "ship" ? own : gated ?? inside?.why ?? own);
      queue.push(child);
    }
    parsed.set(file, { text, masked, strings, excluded, starts: lineStarts(text) });
  }
  const unreached = files.filter((file) => !kind.has(file));
  if (unreached.length) throw new Error(`no module declaration reaches ${unreached.map((f) => posix(relative(src, f))).join(", ")}`);
  return files.map((file) => ({ file, kind: kind.get(file), ...parsed.get(file) }));
}

function childFile(parent, inline, name, pathAttr) {
  const own = basename(parent);
  const base = join(["lib.rs", "main.rs", "mod.rs"].includes(own) ? dirname(parent) : parent.slice(0, -3), ...inline);
  if (pathAttr) return resolve(inline.length ? base : dirname(parent), pathAttr);
  for (const candidate of [join(base, `${name}.rs`), join(base, name, "mod.rs")]) {
    try {
      if (statSync(candidate).isFile()) return candidate;
    } catch {}
  }
  return null;
}

const shipped = (module, offset) => module.kind === "ship" && !module.excluded.some((range) => offset >= range.from && offset < range.to);

const SPAWN = /\b(?:Command::new|posix_spawnp?|execvp?e?|execve)\s*\(/g;
const NETWORK = [
  ["tcp-connect", /\bTcpStream::connect(?:_timeout)?\s*\(/g],
  ["tcp-listen", /\bTcpListener::bind\s*\(/g],
  ["tcp-socket", /\bTcpSocket::new_v[46]\s*\(/g],
  ["udp", /\bUdpSocket::bind\s*\(/g],
  ["unix-connect", /\bUnixStream::connect\s*\(/g],
  ["unix-listen", /\bUnixListener::bind\s*\(/g],
  ["name-lookup", /\b(?:lookup_host|to_socket_addrs|getaddrinfo)\s*\(/g],
  ["tls-client", /\bTlsConnector::from\s*\(/g],
  ["http-client", /\bhttp[12]::handshake\s*\(/g],
  ["ws-client", /\b(?:connect_async|client_async)(?:_tls)?(?:_with_config)?\s*\(/g],
];
export const NODE_TOOL = /^(?:node|nodejs|npm|npx|pnpm|pnpx|yarn|bun|bunx|corepack|deno|volta|nvm|fnm)(?:\.exe|\.cmd|\.ps1)?$|^(?:npx|npm|pnpm|yarn|bunx?) /i;
const URL_HOST = /\b(?:https?|wss?):\/\/([A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+|\[[0-9a-fA-F:]+\])/g;
export const LOOPBACK = new Set(["127.0.0.1", "localhost", "[::1]", "0.0.0.0"]);
const HOSTED_ENV = /\bOMB_(?:CLOUD|ADMIN)_[A-Z0-9_]+/g;

export function scanRust(src = join(repository, "backend/rust/src")) {
  const sites = { spawn: [], network: [], hosts: [], nodeLiterals: [], hostedEnv: [], kinds: {} };
  for (const module of rustModules(src)) {
    const file = posix(relative(repository, module.file));
    sites.kinds[file] = module.kind;
    const at = (offset) => lineOf(module.starts, offset);
    let found;
    SPAWN.lastIndex = 0;
    while ((found = SPAWN.exec(module.masked))) {
      if (!shipped(module, found.index)) continue;
      const open = found.index + found[0].length - 1;
      const argument = module.text.slice(open + 1, matching(module.masked, open)).replace(/\s+/g, " ").trim();
      sites.spawn.push({ file, line: at(found.index), argument });
    }
    for (const [kind, pattern] of NETWORK) {
      pattern.lastIndex = 0;
      while ((found = pattern.exec(module.masked))) if (shipped(module, found.index)) sites.network.push({ file, line: at(found.index), kind });
    }
    for (const literal of module.strings) {
      if (!shipped(module, literal.offset)) continue;
      if (NODE_TOOL.test(literal.value)) sites.nodeLiterals.push({ file, line: at(literal.offset), value: literal.value });
      URL_HOST.lastIndex = 0;
      while ((found = URL_HOST.exec(literal.value))) {
        const host = found[1].toLowerCase();
        if (!LOOPBACK.has(host)) sites.hosts.push({ file, line: at(literal.offset), host });
      }
      HOSTED_ENV.lastIndex = 0;
      while ((found = HOSTED_ENV.exec(literal.value))) sites.hostedEnv.push({ file, line: at(literal.offset), name: found[0] });
    }
  }
  return sites;
}

/** Each package in Cargo.lock (any build of the backend, build scripts included) and the packages that depend on it. */
export function lockedDependents(lock = join(repository, "backend/rust/Cargo.lock")) {
  const dependents = new Map();
  for (const block of readFileSync(lock, "utf8").split("[[package]]").slice(1)) {
    const name = /^name = "([^"]+)"$/m.exec(block)[1];
    if (!dependents.has(name)) dependents.set(name, []);
    const list = /^dependencies = \[([\s\S]*?)\]/m.exec(block)?.[1] ?? "";
    for (const dependency of list.matchAll(/"([^" ]+)/g)) {
      if (!dependents.has(dependency[1])) dependents.set(dependency[1], []);
      dependents.get(dependency[1]).push(name);
    }
  }
  return dependents;
}

/** The desktop main process's own code (what `electron-builder.yml` puts in app.asar), without tests and vendored code. */
export function electronSources(directory = join(repository, "electron")) {
  return walk(directory, (path) => /\.(?:mjs|cjs|js)$/.test(path)
    && !/(?:\.test\.|node-test|[\\/]vendor[\\/]|[\\/]fixtures?[\\/]|test-fixture)/.test(path));
}

function quoted(line) {
  const found = [];
  for (let i = 0; i < line.length; i += 1) {
    const quote = line[i];
    if (quote !== '"' && quote !== "'" && quote !== "`") continue;
    let j = i + 1;
    while (j < line.length && line[j] !== quote) j += line[j] === "\\" ? 2 : 1;
    found.push(line.slice(i + 1, j));
    i = j;
  }
  return found;
}

export function scanElectron() {
  const sites = { hosts: [], nodeLiterals: [] };
  for (const path of electronSources()) {
    const file = posix(relative(repository, path));
    const lines = readFileSync(path, "utf8").split("\n");
    lines.forEach((text, index) => {
      if (/^\s*(?:\/\/|\*|\/\*)/.test(text)) return;
      for (const value of quoted(text)) {
        if (NODE_TOOL.test(value)) sites.nodeLiterals.push({ file, line: index + 1, value });
        for (const url of value.matchAll(URL_HOST)) {
          const host = url[1].toLowerCase();
          if (!LOOPBACK.has(host)) sites.hosts.push({ file, line: index + 1, host });
        }
      }
    });
  }
  return sites;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const rust = scanRust();
  const show = (title, rows, format) => {
    console.log(`\n## ${title} (${rows.length})`);
    for (const row of rows) console.log(`${row.file}:${row.line}\t${format(row)}`);
  };
  show("Rust: process launches", rust.spawn, (r) => r.argument);
  show("Rust: sockets and clients", rust.network, (r) => r.kind);
  show("Rust: external URL hosts in literals", rust.hosts, (r) => r.host);
  show("Rust: Node tool names in literals", rust.nodeLiterals, (r) => JSON.stringify(r.value));
  show("Rust: hosted credential names", rust.hostedEnv, (r) => r.name);
  const electron = scanElectron();
  show("Electron: external URL hosts in literals", electron.hosts, (r) => r.host);
  show("Electron: Node tool names in literals", electron.nodeLiterals, (r) => JSON.stringify(r.value));
  const kinds = Object.values(rust.kinds).reduce((n, k) => ({ ...n, [k]: (n[k] ?? 0) + 1 }), {});
  console.log(`\nRust module files by build: ${JSON.stringify(kinds)}`);
}
