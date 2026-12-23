import { execFileSync } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, readFileSync, readdirSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { executableTarget } from "./prepare-cloudflared.mjs";

const repository = join(dirname(fileURLToPath(import.meta.url)), "..");

export const RUST_TARGETS = Object.freeze({
  "darwin-arm64": "aarch64-apple-darwin",
  "darwin-x64": "x86_64-apple-darwin",
  "linux-x64": "x86_64-unknown-linux-gnu",
  "win32-x64": "x86_64-pc-windows-msvc",
});

export function packageTargets(platform = process.platform) {
  if (platform === "darwin") return ["darwin-arm64", "darwin-x64"];
  if (platform === "linux") return ["linux-x64"];
  if (platform === "win32") return ["win32-x64"];
  throw new Error(`omb-backend packaging is unsupported on ${platform}`);
}

export function parsePrepareOmbBackendArgs(args = [], platform = process.platform, arch = process.arch) {
  if (args.length === 0) return packageTargets(platform);
  const current = `${platform}-${arch}`;
  if (args.length === 1 && args[0] === "--current" && Object.hasOwn(RUST_TARGETS, current)) return [current];
  throw new Error("Usage: node scripts/prepare-omb-backend.mjs [--current]");
}

export function executableName(target) {
  return target.startsWith("win32-") ? "omb-backend.exe" : "omb-backend";
}

export function shippedPackages(metadata) {
  const nodes = new Map(metadata.resolve.nodes.map((node) => [node.id, node]));
  const packages = new Map(metadata.packages.map((pkg) => [pkg.id, pkg]));
  const root = metadata.resolve.root;
  const seen = new Set();
  const pending = [root];
  while (pending.length > 0) {
    const id = pending.pop();
    if (seen.has(id)) continue;
    seen.add(id);
    for (const dependency of nodes.get(id)?.deps ?? []) {
      if (dependency.dep_kinds.some((kind) => kind.kind === null)) pending.push(dependency.pkg);
    }
  }
  seen.delete(root);
  return [...seen].map((id) => packages.get(id))
    .sort((a, b) => a.name.localeCompare(b.name, "en") || a.version.localeCompare(b.version, "en"));
}

const LICENSE_TEXT = /^(licen[cs]e|copying|notice|copyright)([-._].*)?$/i;

export function licenseTexts(pkg, { list = readdirSync, read = (file) => readFileSync(file, "utf8"), isFile = (file) => statSync(file).isFile() } = {}) {
  const directory = dirname(pkg.manifest_path);
  const names = new Set(list(directory).filter((name) => LICENSE_TEXT.test(name)));
  if (pkg.license_file) names.add(pkg.license_file);
  return [...names].sort((a, b) => a.localeCompare(b, "en"))
    .map((name) => join(directory, name))
    .filter((file) => isFile(file))
    .map((file) => ({ name: file.slice(directory.length + 1), text: read(file) }));
}

export function thirdPartyNotices(packages, texts = licenseTexts) {
  const missing = [];
  const sections = packages.map((pkg) => {
    if (!pkg.license && !pkg.license_file) throw new Error(`${pkg.name} ${pkg.version} declares no license`);
    const files = texts(pkg);
    if (files.length === 0) missing.push(`${pkg.name} ${pkg.version}`);
    const head = [`${pkg.name} ${pkg.version}`, `License: ${pkg.license ?? `see ${pkg.license_file}`}`];
    if (pkg.repository) head.push(`Source: ${pkg.repository}`);
    const body = files.length > 0
      ? files.map((file) => `--- ${file.name} ---\n${file.text.trimEnd()}`).join("\n\n")
      : "The crate ships no license file; the SPDX expression above is its license.";
    return `${head.join("\n")}\n\n${body}`;
  });
  const intro = "Third-party Rust crates linked into omb-backend.\n";
  return { text: `${intro}\n${sections.join(`\n\n${"=".repeat(72)}\n\n`)}\n`, missing };
}

function cargoMetadata(rustTarget) {
  const output = execFileSync("cargo", [
    "metadata", "--manifest-path", join(repository, "backend/rust/Cargo.toml"),
    "--locked", "--format-version", "1", "--filter-platform", rustTarget,
  ], { encoding: "utf8", maxBuffer: 256 * 1024 * 1024 });
  return JSON.parse(output);
}

function build(target) {
  const rustTarget = RUST_TARGETS[target];
  const crate = join(repository, "backend/rust");
  const cargo = ["cargo", "build", "--locked", "--release", "--target", rustTarget];
  const env = { ...process.env, CARGO_BUILD_JOBS: process.env.CARGO_BUILD_JOBS || "4" };
  // RUSTSEC-2026-0459 is ignored in deny.toml only because Linux links the pinned SQLite 3.54.1.
  const command = target.startsWith("linux-") ? ["bash", "./pinned-sqlite.sh", "run", ...cargo] : cargo;
  execFileSync(command[0], command.slice(1), { cwd: crate, env, stdio: "inherit" });
  const binary = join(resolve(crate, process.env.CARGO_TARGET_DIR || "target"), rustTarget, "release", executableName(target));
  if (target.startsWith("linux-")) {
    execFileSync("bash", ["./pinned-sqlite.sh", "verify", binary], { cwd: crate, env, stdio: "inherit" });
  }
  return binary;
}

export function prepareOmbBackend(targets, { root = repository, buildTarget = build, metadataFor = cargoMetadata, texts = licenseTexts } = {}) {
  for (const target of targets) {
    const binary = buildTarget(target);
    const actual = executableTarget(readFileSync(binary));
    if (actual !== target) throw new Error(`omb-backend architecture mismatch (expected ${target}, built ${actual})`);
    const notices = thirdPartyNotices(shippedPackages(metadataFor(RUST_TARGETS[target])), texts);
    const finalDirectory = join(root, "dist-native", "omb-backend", target);
    const staging = `${finalDirectory}.staging`;
    rmSync(staging, { recursive: true, force: true });
    mkdirSync(staging, { recursive: true });
    const staged = join(staging, executableName(target));
    copyFileSync(binary, staged);
    if (!target.startsWith("win32-")) chmodSync(staged, 0o755);
    writeFileSync(join(staging, "THIRD-PARTY-NOTICES.txt"), notices.text, { mode: 0o644 });
    rmSync(finalDirectory, { recursive: true, force: true });
    renameSync(staging, finalDirectory);
    const note = notices.missing.length > 0 ? `; ${notices.missing.length} crates ship no license file` : "";
    console.log(`omb-backend staged for ${target}${note}`);
  }
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url) {
  prepareOmbBackend(parsePrepareOmbBackendArgs(process.argv.slice(2)));
}
