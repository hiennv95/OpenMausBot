import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { accessSync, existsSync, readFileSync, readdirSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { upstreamPath } from "./upstream-source.mjs";

const [, , binary] = process.argv;
if (!binary) throw new Error("Usage: node verification/oss-artifact-evidence.mjs <built-default-rust-binary>");
const repository = fileURLToPath(new URL("..", import.meta.url));
const upstream = upstreamPath(".");
const bundle = join(upstream, "dist-server");
const manifest = join(repository, "backend/rust/Cargo.toml");
const artifact = resolve(binary);
const run = (command, args, cwd = repository) => execFileSync(command, args, {
  cwd, encoding: "utf8", maxBuffer: 64 * 1024 * 1024,
}).trim();
const digest = (path) => {
  const bytes = readFileSync(path);
  return { bytes: bytes.length, sha256: createHash("sha256").update(bytes).digest("hex") };
};

assert.throws(() => accessSync(join(upstream, "enterprise")), { code: "ENOENT" });
accessSync(join(bundle, "index.js"));
function files(directory, root = directory, packageScan = false) {
  return readdirSync(directory, { withFileTypes: true }).flatMap((entry) => {
    if (packageScan) assert.notEqual(entry.name.toLowerCase(), "enterprise", "Enterprise path in packaged server");
    assert.ok(entry.isDirectory() || entry.isFile(), `Unexpected entry ${entry.name}`);
    const path = join(directory, entry.name);
    return entry.isDirectory() ? files(path, root, packageScan) : [{ path: relative(root, path), ...digest(path) }];
  }).sort((a, b) => a.path.localeCompare(b.path, "en"));
}

const packageFiles = files(bundle, bundle, true);
const dependencies = new Map();
function installedPackages(node) {
  for (const group of [node.dependencies, node.optionalDependencies]) {
    for (const [alias, pkg] of Object.entries(group ?? {})) {
      const name = pkg.from ?? alias;
      const key = `${name}@${pkg.version}`;
      const previous = dependencies.get(key);
      dependencies.set(key, {
        name, version: pkg.version, license: pkg.license ?? previous?.license ?? null,
        installed: previous?.installed === true || Boolean(pkg.path && existsSync(pkg.path)),
      });
      installedPackages(pkg);
    }
  }
}
for (const project of JSON.parse(run("pnpm", ["--filter", ".", "list", "--prod", "--depth", "Infinity", "--json", "--long"], upstream))) {
  installedPackages(project);
}
assert.ok(dependencies.size > 0, "Expected upstream production dependency metadata");

const rustc = run("rustc", ["-vV"]);
const host = /^host:\s*(.+)$/m.exec(rustc)?.[1];
assert.ok(host, "Cannot identify Rust build host");
const tree = run("cargo", [
  "tree", "--manifest-path", manifest, "--locked", "--target", host,
  "--edges", "normal,build", "--prefix", "none", "--format", "{p}|{l}",
]).split("\n");
let nativeDependencies;
if (process.platform === "darwin") nativeDependencies = run("otool", ["-L", artifact]).split("\n").slice(1).map((line) => line.trim());
if (process.platform === "linux") nativeDependencies = run("readelf", ["-d", artifact]).split("\n")
  .filter((line) => line.includes("(NEEDED)")).map((line) => line.trim());

const sourceNotices = ["LICENSE", "LICENSING.md", "NOTICE"];
console.log(JSON.stringify({
  upstream: {
    commit: readFileSync(new URL("upstream.lock", import.meta.url), "utf8").trim(),
    node: process.version,
    pnpm: run("pnpm", ["--version"], upstream),
    sourceNotices: sourceNotices.map((path) => ({ path, ...digest(join(upstream, path)) })),
    packageFiles,
    productionDependencyMetadata: [...dependencies.values()].sort((a, b) =>
      `${a.name}@${a.version}`.localeCompare(`${b.name}@${b.version}`, "en")),
  },
  rust: {
    target: host,
    rustc,
    artifact: digest(artifact),
    cargoManifest: digest(manifest),
    cargoLock: digest(join(repository, "backend/rust/Cargo.lock")),
    sourceFiles: files(join(repository, "backend/rust/src")),
    sourceNotices: sourceNotices.map((path) => ({ path, ...digest(join(repository, path)) })),
    defaultNormalAndBuildDependencies: [...new Set(tree.map((line) => line.replace(/ \(\*\)$/, "")))].sort(),
    nativeDependencies,
  },
}, null, 2));
