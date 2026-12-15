import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile, rename, symlink, unlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { delimiter, join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { test } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { waitFor } from "../companion/test/e2e/wait.ts";
import { removeTempDir, waitForExit } from "../server/testing/cleanup.ts";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../backend/rust/target/release/omb-backend", import.meta.url));
const fakeCodex = `#!/usr/bin/env node
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const {createInterface} = require("node:readline");
if (Object.hasOwn(process.env, "OPENAI_API_KEY")) {
  fs.writeFileSync(path.join(__dirname, "inherited-api-key"), "");
  process.exit(1);
}
assert.equal(process.env.OMB_DESKTOP_PARENT, undefined);
assert.equal(process.env.HOME, process.env.CODEX_HOME);
assert.equal(process.cwd(), fs.realpathSync(process.env.CODEX_HOME));
assert.deepEqual(process.argv.slice(2), [
  "app-server", "-c", 'model_provider="openai"', "-c", "analytics.enabled=false",
  "-c", "feedback.enabled=false", "-c", "check_for_update_on_startup=false",
]);
const mode = fs.readFileSync(path.join(__dirname, "mode"), "utf8");
fs.appendFileSync(path.join(__dirname, "calls"), JSON.stringify({mode, pid: process.pid}) + "\\n");
if (mode === "fail") process.exit(1);
if (mode === "hang") {
  setInterval(() => {}, 1000);
} else {
  createInterface({input: process.stdin}).on("line", (line) => {
    const request = JSON.parse(line);
    if (request.method === "initialize") process.stdout.write(JSON.stringify({id: request.id, result: {}}) + "\\n");
    if (request.method === "model/list") {
      const respond = () => process.stdout.write(JSON.stringify({id: request.id, result: {
        data: [{id: "offline-model", displayName: "Offline model", isDefault: true}],
      }}) + "\\n");
      if (mode === "delay") {
        const timer = setInterval(() => {
          if (!fs.existsSync(path.join(__dirname, "continue"))) return;
          clearInterval(timer);
          respond();
        }, 20);
      } else {
        respond();
      }
    }
  });
}
`;

test("leased Rust startup refreshes the official cache and preserves the Node cache", {
  skip: process.platform === "win32", timeout: 30_000,
}, async (t) => {
  const fixture = await mkdtemp(join(tmpdir(), "omb-codex-startup-"));
  const directory = join(fixture, "workspace");
  const cli = join(fixture, "bin");
  let child;
  let lines;
  let diagnostics = "";
  const owner = randomBytes(32).toString("base64url");
  const stop = async () => {
    await waitForExit(child, { signal: "SIGTERM" });
    if (child) assert.equal(child.exitCode, 0);
    lines?.close();
    child = null;
  };
  t.after(async () => {
    try { await stop(); } finally { await removeTempDir(fixture); }
  });
  await mkdir(directory);
  const workspaceBin = join(directory, "bin");
  const planted = join(workspaceBin, "codex");
  const linkedBin = join(fixture, "linked-bin");
  await mkdir(workspaceBin);
  await writeFile(planted, '#!/bin/sh\nprintf "ran" > "$0.ran"\n', { mode: 0o700 });
  await mkdir(linkedBin);
  await symlink(planted, join(linkedBin, "codex"));
  const config = join(directory, "config.json");
  await writeFile(join(directory, "environment-id"), randomUUID());
  await mkdir(cli);
  await writeFile(join(cli, "codex"), fakeCodex, { mode: 0o700 });
  const mode = join(cli, "mode");
  await writeFile(mode, "normal");
  const calls = async () => (await readFile(join(cli, "calls"), "utf8")).trim().split("\n").map((line) => JSON.parse(line));
  const predecessor = join(directory, "providers", "engine-models", "codex.json");
  await mkdir(join(directory, "providers", "engine-models"), { recursive: true });
  const oldCache = JSON.stringify({ default: "local::saved", options: [{ id: "local::saved", label: "Saved Local", custom: true }] });
  await writeFile(predecessor, oldCache);
  const catalog = join(directory, "providers", "codex-official", "models.json");
  const start = async () => {
    child = spawn(binary, [], {
      stdio: ["pipe", "pipe", "pipe"],
      env: {
        OMB_DESKTOP_PARENT: "1", OMB_DATA_DIR: directory, HOME: directory,
        PATH: [workspaceBin, linkedBin, cli, process.env.PATH].join(delimiter), OPENAI_API_KEY: "must-not-cross",
      },
    });
    diagnostics = "";
    child.stderr.setEncoding("utf8").on("data", (chunk) => { diagnostics += chunk; });
    child.stdin.end(JSON.stringify({
      type: "openmausbot:desktop-mutation-token", token: owner,
    }) + "\n");
    lines = createInterface({input: child.stdout});
    const [line] = await Promise.race([
      once(lines, "line", {signal: AbortSignal.timeout(5_000)}),
      once(child, "exit").then(([code, signal]) => assert.fail(`Rust exited early: ${code ?? signal}`)),
    ]);
    assert.match(line, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
    return line.split(" ").at(-1);
  };

  await start();
  await waitFor(async () => {
    await assert.rejects(readFile(join(cli, "inherited-api-key")), { code: "ENOENT" },
      "Codex catalog child inherited an API key");
    return readFile(catalog).then(() => true, () => false);
  }, 4_000);
  const initial = JSON.parse(await readFile(catalog, "utf8"));
  assert.deepEqual(initial.options, [{ id: "offline-model", label: "Offline model" }]);
  assert.equal(initial.default, "offline-model");
  assert.ok(initial.checkedAt > 0);
  assert.equal((await calls()).length, 1);
  await assert.rejects(readFile(planted + ".ran"), { code: "ENOENT" });
  assert.equal(await readFile(predecessor, "utf8"), oldCache);
  await stop();

  await start();
  await sleep(350);
  assert.equal((await calls()).length, 1, "fresh cache skips CLI startup");
  await stop();

  const stale = JSON.stringify({ ...initial, checkedAt: 1 });
  await writeFile(catalog, stale);
  await writeFile(config, JSON.stringify({
    instances: { codex: { driver: "codex", environment: { CODEX_HOME: "" } } },
  }));
  await writeFile(mode, "fail");
  await start();
  await waitFor(async () => (await calls()).length >= 3, 4_000);
  await stop();
  assert.deepEqual((await calls()).map(({ mode }) => mode), ["normal", "fail", "fail"]);
  assert.equal(await readFile(catalog, "utf8"), stale, "a failed refresh preserves the cached result");

  await writeFile(mode, "hang");
  const url = await start();
  await waitFor(async () => (await calls()).length >= 4, 4_000);
  const hanging = (await calls()).at(-1).pid;
  const health = await fetch(url + "/api/health", { signal: AbortSignal.timeout(1_000) });
  assert.equal(health.status, 200);
  assert.deepEqual(await health.json(), { app: "openmausbot", pid: child.pid, static: false });
  await stop();
  assert.throws(() => process.kill(hanging, 0), { code: "ESRCH" });
  assert.equal(await readFile(catalog, "utf8"), stale);

  await writeFile(config, JSON.stringify({
    instances: {
      codex: { driver: "codex", enabled: false },
      chatgpt: { driver: "codex" },
      hidden: { driver: "codex", hidden: true },
      custom: { driver: "codex", config: { cli: "/some/other/codex" } },
      local: { driver: "codex", config: { endpoint: "http://127.0.0.1:9" } },
      plan: { driver: "codex", config: { authMode: "chatgpt" } },
      managed: { driver: "codex", config: { managed: true } },
      account: { driver: "codex", environment: { CODEX_HOME: "/some/saved/account" } },
      invalid: { driver: "codex", config: { authMode: null } },
    },
  }));
  await start();
  await sleep(350);
  await stop();
  assert.equal((await calls()).length, 4);
  await writeFile(config, '{"instances":{"claude":{"driver":"claudeAgent"}}}');
  await start();
  await sleep(350);
  await stop();
  assert.equal((await calls()).length, 4, "a saved fleet without Codex stays that way");

  await writeFile(config, '{"instances":{}}');
  await writeFile(mode, "normal");
  await start();
  await waitFor(async () => JSON.parse(await readFile(catalog, "utf8")).checkedAt > 1, 4_000);
  await stop();
  assert.equal((await calls()).length, 5, "an empty fleet uses default Codex");
  await assert.rejects(readFile(planted + ".ran"), { code: "ENOENT" });
  assert.equal(await readFile(predecessor, "utf8"), oldCache);

  const executable = join(cli, "codex");
  const replacement = join(cli, "codex.next");
  const gate = join(cli, "continue");
  await writeFile(config, JSON.stringify({ instances: {
    codex: { driver: "codex" }, officialFixture: { driver: "codex" },
  } }));
  const picker = async (url) => {
    const response = await fetch(url + "/api/instances", {
      headers: { origin: url, "x-openmausbot-desktop-owner": owner }, signal: AbortSignal.timeout(3_000),
    });
    assert.equal(response.status, 200);
    return (await response.json()).instances.find(({ instanceId }) => instanceId === "officialFixture").models;
  };
  let expectedCalls = 5;
  for (const [upgrade, model] of [["replace", "upgraded-model"], ["retarget", "retargeted-model"]]) {
    const previous = await readFile(catalog, "utf8");
    const expired = JSON.stringify({ ...JSON.parse(previous), checkedAt: 1 });
    await writeFile(catalog, expired);
    if (upgrade === "retarget") {
      await rename(executable, join(cli, "codex.a"));
      await symlink("codex.a", executable);
      await writeFile(join(cli, "codex.b"), fakeCodex.replaceAll("offline-model", model), { mode: 0o700 });
      await symlink("codex.b", replacement);
    } else {
      await writeFile(replacement, fakeCodex.replaceAll("offline-model", model), { mode: 0o700 });
    }
    await writeFile(mode, "delay");
    const pending = await start();
    expectedCalls += 1;
    await waitFor(async () => (await calls()).length === expectedCalls, 4_000);
    await rename(replacement, executable);
    assert.deepEqual(await picker(pending), { default: "", options: [] },
      "the picker must not serve an official catalog for a different executable");
    await writeFile(gate, "");
    await waitFor(async () => diagnostics.includes("Codex executable changed")
      || (await readFile(catalog, "utf8")) !== expired, 4_000);
    await stop();
    assert.equal(await readFile(catalog, "utf8"), expired, "a refresh cannot publish after its executable is replaced");
    await unlink(gate);
    await writeFile(catalog, previous);
    await writeFile(mode, "normal");
    const restarted = await start();
    await waitFor(async () => JSON.parse(await readFile(catalog, "utf8")).default === model, 4_000);
    assert.equal((await picker(restarted)).default, model);
    await stop();
    expectedCalls += 1;
    assert.equal((await calls()).length, expectedCalls, "the new executable can refresh on the next startup");
  }
  assert.equal(await readFile(predecessor, "utf8"), oldCache);

  await writeFile(catalog, stale);
  await writeFile(mode, "delay");
  const active = await start();
  await waitFor(async () => (await calls()).length === expectedCalls + 1, 4_000);
  const archived = join(fixture, "archived");
  await rename(directory, archived);
  await mkdir(directory);
  await writeFile(config, '{"instances":{"replacement":{"driver":"codex","hidden":true}}}');
  await writeFile(join(cli, "continue"), "");
  const response = await fetch(active + "/api/instances/hidden", {
    headers: { origin: active, "x-openmausbot-desktop-owner": owner }, signal: AbortSignal.timeout(3_000),
  });
  assert.equal(response.status, 503, "settings refuse the replacement workspace");
  await waitFor(() => diagnostics.includes("workspace lease changed"), 4_000);
  await stop();
  assert.equal(await readFile(join(archived, "providers", "codex-official", "models.json"), "utf8"), stale);
  await assert.rejects(readFile(catalog), { code: "ENOENT" });
});
