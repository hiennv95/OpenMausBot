import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { parse } from "yaml";

const root = fileURLToPath(new URL("..", import.meta.url));
const temporaryDirectories = [];
afterEach(() => {
  for (const directory of temporaryDirectories.splice(0)) rmSync(directory, { recursive: true, force: true });
});

const files = (directory) => readdirSync(directory, { recursive: true }).map(String);

describe("open-source distributions leave out the Enterprise-licensed layer", () => {
  it("the server bundle never builds enterprise/", () => {
    const bundler = readFileSync(join(root, "scripts", "bundle-server.mjs"), "utf8");
    expect(bundler).not.toMatch(/["']enterprise["']/);
  });

  it("the npm package carries no enterprise path even when a stale bundle has one", () => {
    const checkout = mkdtempSync(join(tmpdir(), "omb-npm-oss-"));
    temporaryDirectories.push(checkout);
    writeFileSync(join(checkout, "package.json"), JSON.stringify({ version: "0.0.1", dependencies: {} }));
    for (const file of ["dist-server/index.js", "dist-server/openmausbot.js", "dist-server/enterprise/server/index.js", "dist/index.html", "LICENSE", "enterprise/LICENSE"]) {
      mkdirSync(join(checkout, file, ".."), { recursive: true });
      writeFileSync(join(checkout, file), "");
    }
    mkdirSync(join(checkout, "scripts"));
    copyFileSync(join(root, "scripts", "build-npm-package.mjs"), join(checkout, "scripts", "build-npm-package.mjs"));
    execFileSync(process.execPath, [join(checkout, "scripts", "build-npm-package.mjs")], { stdio: "pipe" });
    const out = join(checkout, "release", "npm");
    expect(files(out).filter((path) => /(^|\/)enterprise(\/|$)/i.test(path))).toEqual([]);
    expect(JSON.parse(readFileSync(join(out, "package.json"), "utf8")).files).not.toContain("enterprise");
  });

  it("the Docker build context excludes enterprise/", () => {
    const ignored = readFileSync(join(root, ".dockerignore"), "utf8").split(/\r?\n/).map((line) => line.trim());
    expect(ignored).toContain("enterprise");
  });

  it("the image check proves the open-source edition, not a loaded enterprise layer", () => {
    const workflow = parse(readFileSync(join(root, ".github", "workflows", "docker.yml"), "utf8"));
    const steps = Object.values(workflow.jobs).flatMap((job) => job.steps ?? []);
    const check = steps.find((step) => /open-source edition/i.test(step.name ?? ""));
    expect(check?.run).toMatch(/no enterprise layer exists/);
    expect(check?.run).toMatch(/test ! -e \/app\/dist-server\/enterprise/);
    expect(steps.some((step) => /enterprise layer/i.test(step.name ?? "") && !/open-source/i.test(step.name ?? ""))).toBe(false);
  });
});
