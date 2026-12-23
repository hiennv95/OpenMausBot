import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { parse } from "yaml";
import { executableName, packageTargets, parsePrepareOmbBackendArgs, prepareOmbBackend, shippedPackages, thirdPartyNotices } from "./prepare-omb-backend.mjs";

const machO = (cpu) => {
  const bytes = Buffer.alloc(32);
  bytes.writeUInt32LE(0xfeedfacf, 0);
  bytes.writeUInt32LE(cpu, 4);
  return bytes;
};
const ARM64 = 0x0100000c;
const X64 = 0x01000007;

const dirs = [];
const scratch = () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "omb-prepare-backend-"));
  dirs.push(dir);
  return dir;
};
afterEach(() => {
  for (const dir of dirs.splice(0)) fs.rmSync(dir, { recursive: true, force: true });
});

const pkg = (name, extra = {}) => ({ id: `${name}-id`, name, version: "1.0.0", license: "MIT", manifest_path: `/crates/${name}/Cargo.toml`, ...extra });
const edge = (name, kind = null) => ({ pkg: `${name}-id`, dep_kinds: [{ kind, target: null }] });
const metadata = {
  packages: [pkg("omb-backend"), pkg("serde"), pkg("tokio"), pkg("proptest"), pkg("cc")],
  resolve: {
    root: "omb-backend-id",
    nodes: [
      { id: "omb-backend-id", deps: [edge("tokio"), edge("proptest", "dev"), edge("cc", "build")] },
      { id: "tokio-id", deps: [edge("serde")] },
      { id: "serde-id", deps: [] },
      { id: "proptest-id", deps: [] },
      { id: "cc-id", deps: [] },
    ],
  },
};

describe("omb-backend packaging", () => {
  it("builds every architecture the desktop package ships, or only this host with --current", () => {
    expect(packageTargets("darwin")).toEqual(["darwin-arm64"]);
    expect(packageTargets("win32")).toEqual(["win32-x64"]);
    expect(parsePrepareOmbBackendArgs([], "linux", "x64")).toEqual(["linux-x64"]);
    expect(parsePrepareOmbBackendArgs(["--current"], "darwin", "arm64")).toEqual(["darwin-arm64"]);
    expect(() => parsePrepareOmbBackendArgs(["--current"], "linux", "arm64")).toThrow(/Usage/);
    expect(() => parsePrepareOmbBackendArgs(["--release"], "darwin", "arm64")).toThrow(/Usage/);
    expect(executableName("win32-x64")).toBe("omb-backend.exe");
    expect(executableName("linux-x64")).toBe("omb-backend");
  });

  it("lists only crates linked into the binary, not dev or build dependencies", () => {
    expect(shippedPackages(metadata).map((p) => p.name)).toEqual(["serde", "tokio"]);
  });

  it("writes each crate's license text and names crates that ship none", () => {
    const texts = (p) => (p.name === "serde" ? [{ name: "LICENSE-MIT", text: "MIT text\n" }] : []);
    const { text, missing } = thirdPartyNotices(shippedPackages(metadata), texts);
    expect(text).toContain("serde 1.0.0\nLicense: MIT");
    expect(text).toContain("--- LICENSE-MIT ---\nMIT text");
    expect(missing).toEqual(["tokio 1.0.0"]);
    expect(() => thirdPartyNotices([pkg("bare", { license: null })], () => [])).toThrow(/declares no license/);
  });

  it("stages the binary and notices, and refuses a binary built for another architecture", () => {
    const root = scratch();
    const built = path.join(root, "built");
    fs.writeFileSync(built, machO(ARM64));
    const options = { root, buildTarget: () => built, metadataFor: () => metadata, texts: () => [] };
    prepareOmbBackend(["darwin-arm64"], options);
    const staged = path.join(root, "dist-native/omb-backend/darwin-arm64");
    expect(fs.readdirSync(staged).sort()).toEqual(["THIRD-PARTY-NOTICES.txt", "omb-backend"]);
    expect(fs.statSync(path.join(staged, "omb-backend")).mode & 0o777).toBe(0o755);
    fs.writeFileSync(built, machO(X64));
    expect(() => prepareOmbBackend(["darwin-arm64"], options)).toThrow(/expected darwin-arm64, built darwin-x64/);
    expect(fs.readFileSync(path.join(staged, "omb-backend")).readUInt32LE(4)).toBe(ARM64);
  });
});

describe("the desktop package", () => {
  const config = parse(fs.readFileSync(new URL("../electron-builder.yml", import.meta.url), "utf8"));
  const scripts = JSON.parse(fs.readFileSync(new URL("../package.json", import.meta.url), "utf8")).scripts;

  it.each([
    ["mac", "darwin-${arch}", "omb-backend"],
    ["win", "win32-x64", "omb-backend.exe"],
    ["linux", "linux-x64", "omb-backend"],
  ])("%s ships the staged binary and its notices at the resource root", (platform, target, name) => {
    const entries = config[platform].extraResources.map(({ from, to }) => `${from} -> ${to}`);
    expect(entries).toContain(`dist-native/omb-backend/${target}/${name} -> ${name}`);
    expect(entries).toContain(`dist-native/omb-backend/${target}/THIRD-PARTY-NOTICES.txt -> licenses/omb-backend-THIRD-PARTY-NOTICES.txt`);
  });

  it("leaves the Enterprise-licensed server layer out", () => {
    const server = config.extraResources.find(({ to }) => to === "server");
    expect(server).toEqual({ from: "dist-server", to: "server", filter: ["**/*", "!enterprise/**"] });
  });

  it("builds macOS for Apple silicon only, and the release feeds list no Intel file", () => {
    for (const target of config.mac.target) expect(target.arch).toEqual(["arm64"]);
    for (const workflow of ["release.yml", "sync-published-release.yml"]) {
      const text = fs.readFileSync(new URL(`../.github/workflows/${workflow}`, import.meta.url), "utf8");
      expect(text, workflow).not.toMatch(/-x64\.(dmg|zip)|intel\.dmg|release\/mac\/OpenMausBot\.app/);
    }
  });

  it("stages omb-backend before every package build", () => {
    expect(scripts["package:prepare"]).toContain("pnpm build:rust-backend");
    expect(scripts["build:rust-backend"]).toBe("node scripts/prepare-omb-backend.mjs");
  });
});
