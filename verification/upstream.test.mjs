import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFileSync, statSync } from "node:fs";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { upstreamPath } from "./upstream-source.mjs";

const cwd = fileURLToPath(new URL("..", import.meta.url));
const read = (file) => readFileSync(new URL(file, import.meta.url), "utf8");
const git = (...args) => execFileSync("git", args, { cwd, encoding: "utf8" });
const revision = read("upstream.lock").trim();
const features = JSON.parse(read("upstream-features.json"));
const dispositions = new Set([
  "preserved", "migrated", "standalone-equivalent", "enterprise-excluded",
  "hosted-unsupported", "deferred", "unverified",
]);

test("the upstream reference is a full commit present in Git", () => {
  assert.match(revision, /^[0-9a-f]{40}$/);
  assert.equal(git("cat-file", "-t", revision).trim(), "commit");
});

test("the upstream reference is v0.1.213 and has the expected tree", () => {
  assert.equal(revision, "7e949472abb5b3d55549423665845e325070de2a");
  assert.equal(git("rev-parse", `${revision}^{tree}`).trim(), "004bfd646aa7339c0e9b8b7f2262b62ce4c8b2b0");
});

test("feature records cite sources and tests from the pinned upstream tree", () => {
  const tracked = new Set(git("ls-tree", "-r", "--name-only", "-z", revision).split("\0"));
  const ids = new Set();
  assert.ok(features.length > 0);
  for (const feature of features) {
    assert.match(feature.id, /^[a-z][a-z0-9-]+$/);
    assert.ok(!ids.has(feature.id), `Duplicate feature ${feature.id}`);
    ids.add(feature.id);
    for (const field of ["behavior", "stateOwner", "security", "license", "compatibility", "status"]) {
      assert.ok(feature[field]?.trim(), `${feature.id} needs ${field}`);
    }
    assert.ok(Array.isArray(feature.externalDependencies), feature.id);
    for (const field of ["sources", "callers", "acceptanceTests"]) {
      assert.ok(feature[field]?.length, `${feature.id} needs ${field}`);
      for (const path of feature[field]) {
        assert.ok(tracked.has(path), `${feature.id}: ${path} is missing at ${revision}`);
      }
    }
    for (const path of feature.referenceEvidence ?? []) {
      assert.ok(statSync(new URL(`../${path}`, import.meta.url)).isFile(), `${feature.id}: missing reference check ${path}`);
    }
    assert.ok(dispositions.has(feature.disposition), feature.id);
  }
});

test("every pinned server route, Companion and phone protocol module is represented in the inventory", () => {
  const classified = new Set(features.flatMap(({ sources }) => sources));
  for (const tree of ["server/routes", "companion/src", "packages/phone-protocol/src"]) {
    const modules = git("ls-tree", "-r", "--name-only", "-z", revision, "--", tree)
      .split("\0")
      .filter((path) => path.endsWith(".ts") && !path.endsWith(".test.ts"));
    assert.ok(modules.length > 0, tree);
    assert.deepEqual(modules.filter((path) => !classified.has(path)), [], tree);
  }
});

test("every pinned request handler outside server/routes is represented in the inventory", () => {
  const classified = new Set(features.flatMap(({ sources }) => sources));
  const handlers = git("grep", "-l", "-z", "return PASS;", revision, "--", "server", ":!server/routes", ":!*.test.ts", ":!**/testing/**")
    .split("\0").filter(Boolean).map((path) => path.slice(revision.length + 1));
  assert.ok(handlers.length > 20);
  assert.deepEqual(handlers.filter((path) => !classified.has(path)), []);
});

test("the inventory covers the pinned desktop bridge, CLI declarations and MCP stdio tools", () => {
  const source = (path) => git("show", `${revision}:${path}`);
  const expectCoverage = (field, expected) => {
    const classified = features.flatMap(({ contracts }) => contracts?.[field] ?? []);
    assert.ok(expected.length > 0, field);
    assert.deepEqual(classified.sort(), [...new Set(expected)].sort(), field);
  };
  const { paths } = JSON.parse(source("electron/bridge-contract.json"));
  expectCoverage("desktopBridgeNamespaces", paths.map((path) => path.split(".")[0]));

  const headless = /^const VERBS:.*? = \{\n([\s\S]*?)^\};/m.exec(source("server/headless/args.ts"));
  assert.ok(headless);
  expectCoverage("headlessCommands", [...headless[1].matchAll(/^  (?:"([^"]+)"|([\w-]+)): \{/gm)]
    .map((match) => match[1] ?? match[2]));

  const cli = source("server/cli.ts");
  const classic = /^const COMMANDS = (\[.*\]);$/m.exec(cli);
  assert.ok(classic);
  const dispatched = [...cli.matchAll(/^  if \(argv\[0\] === "(\w+)"\) return run\w+Cli\(/gm)].map((match) => match[1]);
  const alias = /^  if \(argv\[0\] === "(account)"\)/m.exec(source("server/cli-usage.ts"));
  assert.ok(alias);
  expectCoverage("serverCommands", [...JSON.parse(classic[1]), ...dispatched, alias[1]]);

  const stdio = /^export const TOOLS: McpToolDefinition\[\] = \[\n([\s\S]*?)^\];/m.exec(source("scripts/mcp-server.ts"));
  assert.ok(stdio);
  expectCoverage("mcpStdioTools", [...stdio[1].matchAll(/^    name: "(\w+)",$/gm)].map((entry) => entry[1]));
});

function schemaKeys(source, opener) {
  const start = source.indexOf(opener);
  assert.ok(start >= 0, opener);
  const keys = [];
  const lines = source.slice(start + opener.length).split("\n").slice(1);
  for (const [index, line] of lines.entries()) {
    const own = /^  ([A-Za-z_$][\w$]*)\??:/.exec(line);
    if (own) keys.push(own[1]);
    if (!line.startsWith("}")) continue;
    if (line.includes(".extend({")) {
      const rest = [line.slice(line.indexOf(".extend({")), ...lines.slice(index + 1)].join("\n");
      const extension = rest.slice(0, rest.indexOf("})") + 2);
      keys.push(...[...extension.matchAll(/([A-Za-z_$][\w$]*)\??:\s*z\./g)].map((match) => match[1]));
    }
    return keys;
  }
  assert.fail(`unterminated ${opener}`);
}

test("the inventory names every pinned config.json field and feature switch", () => {
  const config = git("show", `${revision}:server/config.ts`);
  const expected = [
    ...schemaKeys(config, "const appConfigSchema = z.object({").map((key) => `app.${key}`),
    ...schemaKeys(config, "const storedAppConfigSchema = appConfigSchema.extend(helperStoredShape).extend({").map((key) => `app.${key}`),
    ...schemaKeys(git("show", `${revision}:server/side-jobs.ts`), "export const helperStoredShape = {").map((key) => `app.${key}`),
    ...schemaKeys(config, "const featureConfigSchema = z.object({").map((key) => `features.${key}`),
  ];
  assert.ok(expected.length > 60);
  const classified = features.flatMap(({ contracts }) => contracts?.configFields ?? []);
  assert.deepEqual([...new Set(classified)].sort(), [...new Set(expected)].sort());
});

test("the inventory names every data-directory entry the pinned code joins by literal name", () => {
  const roots = "DATA_DIR|dataDir|this\\.dataDir|deps\\.dataDir|opts\\.dataDir|options\\.dataDir";
  const output = git("grep", "-h", "-E", `join\\((${roots}), "[^"]+"`, revision, "--", "server", "electron", "companion/src", "shared", "packages",
    ":!*.test.ts", ":!*.test.mjs", ":!*.node-test.mjs", ":!**/testing/**", ":!enterprise");
  const expected = new Set([...output.matchAll(new RegExp(`join\\((?:${roots}), "([^"]+)"`, "g"))].map((match) => match[1].split("/")[0]));
  assert.ok(expected.size > 100);
  const classified = features.flatMap(({ contracts }) => contracts?.durableFiles ?? []);
  assert.equal(new Set(classified).size, classified.length, "each durable entry belongs to one row");
  assert.deepEqual(classified.sort(), [...expected].sort());
});

test("the inventory names every OMB_ environment variable in pinned product code", () => {
  const output = git("grep", "-h", "-o", "-E", "OMB_[A-Z0-9_]*[A-Z0-9]", revision, "--", "server", "electron", "companion/src", "shared", "packages", "src",
    ":!*.test.ts", ":!*.test.tsx", ":!*.test.mjs", ":!*.node-test.mjs", ":!**/testing/**", ":!enterprise", ":!**/*.md");
  const expected = new Set(output.trim().split("\n"));
  assert.ok(expected.size > 300);
  const classified = features.flatMap(({ contracts }) => contracts?.environment ?? []);
  assert.equal(new Set(classified).size, classified.length, "each variable belongs to one row");
  assert.deepEqual(classified.sort(), [...expected].sort());
});

test("pinned MCP stdio advertises all inventoried tools", {
  skip: !process.env.OMB_VERIFY_UPSTREAM_SOURCE && "run through verification/with-upstream.mjs",
}, () => {
  const input = JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/list" }) + "\n";
  const output = execFileSync(process.execPath, [upstreamPath("scripts/mcp-server.ts")], {
    input, encoding: "utf8", timeout: 5_000, stdio: ["pipe", "pipe", "pipe"],
  });
  const response = JSON.parse(output);
  assert.equal(response.id, 1);
  assert.deepEqual(response.result.tools.map(({ name }) => name).sort(),
    features.flatMap(({ contracts }) => contracts?.mcpStdioTools ?? []).sort());
});

test("every registered upstream provider has a source and an explicit disposition", () => {
  const source = git("show", `${revision}:server/drivers/builtIn.ts`);
  const imports = new Map([...source.matchAll(/^import \{ (\w+) \} from "\.\/(.+)";$/gm)]
    .map(([, name, path]) => [name, `server/drivers/${path}`]));
  const [, list] = /BUILT_IN_DRIVERS:[^=]+ = \[\n([\s\S]*?)^\];/m.exec(source) ?? [];
  assert.ok(list);
  const registered = [...list.matchAll(/^  (\w+),$/gm)].map(([, name]) => name);
  const { providerDrivers } = features.find(({ id }) => id === "engine-adapters");
  assert.ok(registered.length > 0);
  assert.deepEqual(providerDrivers.map(({ name }) => name).sort(), registered.sort());
  const tracked = new Set(git("ls-tree", "-r", "--name-only", "-z", revision, "--", "server/drivers").split("\0"));
  for (const { name, source, disposition, evidence } of providerDrivers) {
    assert.equal(source, imports.get(name));
    assert.ok(tracked.has(source), source);
    assert.ok(dispositions.has(disposition), name);
    assert.ok(evidence.trim());
  }
});

const rustSource = (path) => readFileSync(new URL(`../${path}`, import.meta.url), "utf8");

function rustProduct(path) {
  const lines = rustSource(path).split("\n");
  const end = lines.findIndex((line, index) => line === "#[cfg(test)]" && /^mod \w+ \{/.test(lines[index + 1] ?? ""));
  return (end < 0 ? lines : lines.slice(0, end)).join("\n");
}

test("the Rust routes, commands and modules the inventory names are still in the Rust product code", () => {
  const rows = features.filter(({ rust }) => rust);
  assert.ok(rows.length > 30);
  for (const { id, rust } of rows) {
    for (const { path, file } of rust.routes ?? []) {
      assert.match(file, /^backend\/rust\/src\/.+\.rs$/, id);
      assert.ok(rustProduct(file).includes(`"${path}"`), `${id}: ${file} no longer names the route ${path}`);
    }
    const main = rustProduct("backend/rust/src/main.rs");
    for (const command of rust.commands ?? []) {
      assert.ok(main.includes(`OsStr::new("${command}")`) || main.includes(`Some("${command}")`), `${id}: omb-backend no longer dispatches ${command}`);
    }
    for (const path of rust.modules ?? []) {
      const [, parent, name] = /^(backend\/rust\/src(?:\/.+)?)\/(\w+)\.rs$/.exec(path) ?? [];
      assert.ok(name, `${id}: ${path} is not a Rust module path`);
      assert.ok(statSync(new URL(`../${path}`, import.meta.url)).isFile(), `${id}: missing module ${path}`);
      const declarers = parent === "backend/rust/src" ? ["backend/rust/src/lib.rs", "backend/rust/src/main.rs"] : [`${parent}.rs`, `${parent}/mod.rs`];
      const declared = declarers.some((file) => {
        try { return new RegExp(`^\\s*(?:pub(?:\\([\\w:]+\\))? )?mod ${name};`, "m").test(rustProduct(file)); } catch { return false; }
      });
      assert.ok(declared, `${id}: ${path} is no longer declared as a module`);
    }
  }
});

test("every vendor-run host in pinned product code is named by one inventory row", () => {
  const vendor = /(?:^|\.)(?:openmausbot\.com|mausbot\.com|fly\.dev|workers\.dev|posthog\.com|dodopayments\.com|composio\.dev|githubusercontent\.com)$/;
  const output = git("grep", "-h", "-o", "-E", "https?://[A-Za-z0-9.-]+", revision, "--", "server", "electron", "companion/src", "shared", "packages", "src",
    ":!*.test.ts", ":!*.test.tsx", ":!*.test.mjs", ":!*.node-test.mjs", ":!**/testing/**", ":!**/fixtures/**", ":!enterprise", ":!**/*.md");
  const expected = new Set(output.trim().split("\n").map((url) => url.replace(/^https?:\/\//, "").toLowerCase()).filter((host) => vendor.test(host)));
  assert.ok(expected.size > 10);
  const classified = features.flatMap(({ contracts }) => contracts?.networkHosts ?? []);
  assert.equal(new Set(classified).size, classified.length, "each host belongs to one row");
  assert.deepEqual(classified.sort(), [...expected].sort());
});
