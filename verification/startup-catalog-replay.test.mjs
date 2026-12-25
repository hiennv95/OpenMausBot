import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { copyFile, mkdir, mkdtemp, open, readFile, writeFile } from "node:fs/promises";
import { mkdirSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { delimiter, dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { pathToFileURL } from "node:url";
import { waitFor } from "../companion/test/e2e/wait.ts";
import { removeTempDir, waitForExit } from "../server/testing/cleanup.ts";
import { openSse } from "../server/testing/sse.ts";
import { freePortBlock } from "../server/testing/ports.ts";
import { verificationServerArgs, verificationServerEnvironment } from "../scripts/control-omb.ts";
import { copyVerificationWorkspace, launchVerificationServer, upstreamPath } from "./upstream-source.mjs";

const binary = process.env.OMB_RUST_STARTUP_SSE_BIN;
const cachePath = "providers/engine-models/claude.json";
const stale = {
  default: "fixture-stale-claude",
  options: [{ id: "fixture-stale-claude", label: "Fixture stale Claude" }],
  checkedAt: 0,
  build: "fixture-old-build",
};
const cache = async (root, path = cachePath) => JSON.parse(await readFile(join(root, path), "utf8"));

async function replay(base) {
  const response = await fetch(base + "/api/bots", { signal: AbortSignal.timeout(5_000) });
  assert.equal(response.status, 200);
  const { cursor } = await response.json();
  assert.match(cursor, /^[\w-]+:\d+$/);
  const [epoch, raw] = cursor.split(":");
  const sequence = Number(raw);
  const stream = await openSse(`${base}/api/events?frames=thread&since=${encodeURIComponent(epoch + ":0")}`);
  try {
    const hello = await stream.until((frame) => frame.kind === "hello", 5_000);
    assert.equal(hello.resumed, true);
    if (sequence > 0) await stream.until((frame) => frame.seq === sequence, 5_000);
    return stream.frames
      .filter((frame) => Number.isInteger(frame.seq) && frame.seq <= sequence)
      .map(({ kind, seq }) => ({ kind, seq }));
  } finally {
    stream.close();
  }
}

async function fixture(t, configure, rustEnv, { path = cachePath, initialCatalog = stale, nodeFiles = {} } = {}) {
  const owner = randomBytes(32).toString("base64url");
  const root = await mkdtemp(join(tmpdir(), "omb-startup-catalog-sse-"));
  let child;
  t.after(async () => {
    await waitForExit(child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  execFileSync(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, "seed-http", randomUUID()], {
    env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: dirname(process.execPath) },
    timeout: 15_000,
  });
  const node = await launchVerificationServer({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0",
  }, undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (config, dir) => {
    configure?.(config);
    copyVerificationWorkspace(root, dir);
    const catalogFile = join(dir, path);
    mkdirSync(dirname(catalogFile), { recursive: true });
    writeFileSync(catalogFile, JSON.stringify(initialCatalog));
    for (const [file, text] of Object.entries(nodeFiles)) {
      mkdirSync(dirname(join(dir, file)), { recursive: true });
      writeFileSync(join(dir, file), text);
    }
  });
  t.after(() => node.close());
  await mkdir(join(root, dirname(path)), { recursive: true });
  await writeFile(join(root, path), JSON.stringify(initialCatalog));
  for (const path of ["config.json", "environment-id"]) await copyFile(join(node.info.dataDir, path), join(root, path));
  child = spawn(binary, [], {
    env: { OMB_DESKTOP_PARENT: "1", OMB_DATA_DIR: root, HOME: root, PATH: [dirname(process.execPath), "/usr/bin", "/bin"].join(delimiter), ...rustEnv },
    stdio: ["pipe", "pipe", "inherit"],
  });
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  const lines = createInterface({ input: child.stdout });
  t.after(() => lines.close());
  const [announced] = await Promise.race([
    once(lines, "line", { signal: AbortSignal.timeout(10_000) }),
    once(child, "exit").then(([code, signal]) => assert.fail(`Rust exited before listening: ${code ?? signal}`)),
  ]);
  assert.match(announced, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  const rust = announced.split(" ").at(-1);
  if (initialCatalog === stale) {
    await waitFor(async () => (await cache(node.info.dataDir, path)).default !== stale.default, 15_000);
  }
  return { node, owner, root, rust };
}

async function catalog(directory) {
  const { checkedAt: _checkedAt, build: _build, ...models } = await cache(directory);
  return models;
}

test("the default backend replays the Claude startup catalog refresh like pinned Node", {
  skip: !binary, timeout: 45_000,
}, async (t) => {
  const { node, root, rust } = await fixture(t);
  await waitFor(async () => (await cache(root)).default !== stale.default, 3_000);
  const [nodeEvents, rustEvents] = await Promise.all([replay(node.info.url), replay(rust)]);
  assert.ok(nodeEvents.some((frame) => frame.kind === "config"), JSON.stringify(nodeEvents));
  t.diagnostic(JSON.stringify({
    node: { catalog: (await cache(node.info.dataDir)).default, events: nodeEvents },
    rust: { catalog: (await cache(root)).default, events: rustEvents },
  }));
  assert.deepEqual(rustEvents, nodeEvents);
  assert.deepEqual(await catalog(root), await catalog(node.info.dataDir));
  assert.ok(rustEvents.some(({ kind }) => kind === "config"), JSON.stringify(rustEvents));
});

test("the default backend refreshes the bundled Claude catalog at startup like pinned Node", {
  skip: !binary, timeout: 45_000,
}, async (t) => {
  const { node, root } = await fixture(t);
  const nodeCatalog = await catalog(node.info.dataDir);
  assert.notEqual(nodeCatalog.default, stale.default);
  await waitFor(async () => (await cache(root)).default !== stale.default, 3_000);
  assert.deepEqual(await catalog(root), nodeCatalog);
});

async function readOwnerConfig(base, owner) {
  const response = await fetch(base + "/api/config", {
    headers: { origin: base, "x-openmausbot-desktop-owner": owner },
    signal: AbortSignal.timeout(5_000),
  });
  assert.equal(response.status, 200);
  return response.json();
}

for (const enabled of [undefined, true]) {
  test(`standalone safety-floor config matches pinned Node when ${enabled ? "enabled" : "unset"}`, {
    skip: !binary, timeout: 45_000,
  }, async (t) => {
    const { node, owner, rust } = await fixture(t, (config) => {
      if (enabled) config.safetyFloor = { enabled };
    });
    const oracle = (await readOwnerConfig(node.info.url, owner)).safetyFloor;
    assert.deepEqual(oracle, { enabled: Boolean(enabled) });
    assert.deepEqual((await readOwnerConfig(rust, owner)).safetyFloor, oracle);
  });
}

test("standalone safety-floor config matches pinned Node's environment override", {
  skip: !binary, timeout: 45_000,
}, async (t) => {
  const env = { OMB_SAFETY_FLOOR: "\uFEFF 1 \u00A0" };
  const safetyFloor = { enabled: false };
  const { owner, root, rust } = await fixture(t, (config) => {
    config.safetyFloor = safetyFloor;
  }, env);
  const oracle = execFileSync(process.execPath, ["--input-type=module", "--eval", `
    const { safetyFloorEnabled } = await import(process.argv[1]);
    process.stdout.write(JSON.stringify({ enabled: safetyFloorEnabled({ safetyFloor: { enabled: false } }) }));
  `, pathToFileURL(upstreamPath("server/safety-floor-gate.ts")).href], {
    env: { HOME: root, OMB_DATA_DIR: root, PATH: dirname(process.execPath), ...env },
    encoding: "utf8",
    timeout: 5_000,
  });
  assert.deepEqual(JSON.parse(oracle), { enabled: true });
  assert.deepEqual((await readOwnerConfig(rust, owner)).safetyFloor, JSON.parse(oracle));
});

const helperSettings = [
  ["defaults", {}, "jev", undefined],
  ["OpenRouter shares the engine key", {
    decider: { provider: "jev", enabled: true },
    openrouter: { key: "fixture-route-key" },
  }, "openrouter", "openrouter"],
  ["Workers AI and timeout precedence", {
    decider: {
      provider: "openrouter", enabled: true, workersAiToken: "fixture-workers-key",
      workersAiAccountId: "0123456789ABCDEF0123456789ABCDEF", openrouterKey: "fixture-route-key",
      workersAiBaseUrl: "http://127.0.0.1:9", jobs: { roomRouting: false, turnEffort: true },
      timeouts: { roomRoutingMs: 5050 },
    },
  }, "workersai", "workersai"],
  ["custom decisions and separate extraction", {
    decider: {
      provider: "custom", enabled: true, customKey: "fixture-custom-key",
      customBaseUrl: " http://127.0.0.1:9/v1 ", customModel: " fixture/model ", customApi: "chat",
      openrouterKey: "fixture-route-key", openrouterBaseUrl: "http://127.0.0.1:9",
    },
  }, "custom", "openrouter"],
  ["shared key is withheld from a different URL", {
    decider: { provider: "openrouter", openrouterBaseUrl: "http://127.0.0.1:9", enabled: true },
    openrouter: { key: "fixture-route-key" },
    tts: { geminiKey: "fixture-gemini-key" },
  }, "gemini", undefined],
  ["helpers are off despite saved keys", {
    decider: { provider: "off", key: "fixture-jev-key", openrouterKey: "fixture-route-key" },
  }, "jev", "openrouter"],
];

for (const [name, settings, provider, extraction] of helperSettings) {
  test(`standalone helper config matches pinned Node for ${name}`, {
    skip: !binary, timeout: 45_000,
  }, async (t) => {
    const { node, owner, rust } = await fixture(t, (config) => Object.assign(config, settings));
    const select = ({ decider, helpers }) => ({ decider, helpers });
    const expected = select(await readOwnerConfig(node.info.url, owner));
    assert.equal(expected.decider.provider, provider);
    assert.equal(expected.helpers.extraction.provider, extraction);
    const actual = select(await readOwnerConfig(rust, owner));
    assert.doesNotMatch(JSON.stringify(actual), /fixture-(route|custom|gemini|jev|workers)-key/);
    assert.deepEqual(actual, expected);
  });
}

const connectedSettings = [
  ["defaults", {}, "unavailable"],
  ["saved service keys", {
    hindsight: { key: "fixture-hindsight-key", enabled: true },
    composio: { apiKey: "ak_fixture-composio-key" }, box: { token: "boat_fixture-boat-token" },
    threadTitles: { model: { instanceId: "claude", model: "claude-haiku-4-5" }, followUp: true },
  }, "self-hosted"],
  ["a personal Composio key without its organization", {
    composio: { apiKey: "uak_fixture-composio-key" },
  }, "unavailable"],
  ["a personal Composio key with its organization", {
    composio: { apiKey: "uak_fixture-composio-key", personal: { orgId: "org-1", orgName: " Fixture ", projectId: "project-1" } },
  }, "self-hosted"],
  ["a personal Composio key whose organization has no name", {
    composio: { apiKey: "uak_fixture-composio-key", personal: { orgId: "org-1", projectId: "project-1" } },
  }, "self-hosted"],
];
for (const [name, settings, mode] of connectedSettings) {
  test(`standalone connected-service config matches pinned Node for ${name}`, {
    skip: !binary, timeout: 45_000,
  }, async (t) => {
    const { node, owner, rust } = await fixture(t, (config) => Object.assign(config, settings));
    const select = ({ waitingForRoom, fleet, managedPolicy, hindsight, composio, box, threadTitles: { model, followUp } }) =>
      ({ waitingForRoom, fleet, managedPolicy, hindsight, composio, box, threadTitles: { model, followUp } });
    const expected = select(await readOwnerConfig(node.info.url, owner));
    assert.equal(expected.composio.mode, mode);
    const status = await readOwnerConfig(rust, owner);
    assert.deepEqual(select(status), expected);
    // This backend has none of these yet, so it must not offer them.
    assert.deepEqual(status.toolGroups.filter((group) => !["data", "pages"].includes(group)), []);
    assert.deepEqual(status.threadTitles.instances, []);
    assert.equal(status.browserEngine.kind, "unavailable");
    assert.equal(status.features.savedStepsHere, false);
    assert.equal(status.features.roomFeed, undefined);
  });
}

const imageSettings = [
  ["defaults", {}, "openai", false],
  ["automatic connections use the first available provider", {
    openai: { key: "fixture-openai-media-credential" },
    tts: { geminiKey: "fixture-gemini-media-credential" },
    openrouter: { key: "fixture-router-media-credential" },
  }, "openai", true],
  ["a custom fallback is ready with its saved model and no key", {
    imageGen: {
      primary: { provider: "modelgo" }, fallback: { provider: "custom" },
      customUrl: "http://127.0.0.1:9/v1/images/generations/", customModel: " fixture/example-image ",
      maxPerTurn: 7, complexity: "low",
    },
  }, "modelgo", true],
  ["credential text in saved model fields is suppressed", {
    imageGen: {
      primary: { provider: "gemini", model: "fixture-gemini-media-credential" },
      fallback: { provider: "gemini", model: "sk-fixture-image-model-credential" },
      geminiKey: "fixture-gemini-media-credential",
    },
  }, "gemini", true],
  ["unsafe remote HTTP is ignored", {
    imageGen: {
      primary: { provider: "custom", model: "fixture/example-image" },
      customUrl: "http://public.example.invalid/v1",
    },
  }, "custom", false],
];
for (const [name, settings, provider, ready] of imageSettings) {
  test(`standalone image config matches pinned Node for ${name}`, {
    skip: !binary, timeout: 45_000,
  }, async (t) => {
    const { node, owner, rust } = await fixture(t, (config) => Object.assign(config, settings));
    const expected = (await readOwnerConfig(node.info.url, owner)).imageGen;
    assert.equal(expected.provider, provider);
    assert.equal(expected.ready, ready);
    const actual = (await readOwnerConfig(rust, owner)).imageGen;
    assert.doesNotMatch(JSON.stringify(actual) ?? "", /(?:fixture-.*-media-credential|sk-fixture-image-model-credential)/);
    assert.deepEqual(actual, expected);
  });
}

for (const [name, changes, reviewSteps] of [
  ["defaults", {}, 10],
  ["configured flags and review steps", {
    skillAuthoring: false, skillReview: true, skillReviewSteps: 7,
    skillsLibrary: true, browser: false, sharedComputers: true,
    claudeUserMcp: true, continueAfterLimit: true, claudeUserSkills: true,
    autoRecall: false, roomMemoryCapture: true, parallelRoomJobs: false,
    savedSteps: false, skillBurger: false, usbPhoneTakeover: true,
  }, 7],
  ["review steps below the minimum", { skillReviewSteps: 1 }, 10],
  ["review steps above the maximum", { skillReviewSteps: 101 }, 10],
]) {
  test(`standalone feature config matches pinned Node for ${name}`, {
    skip: !binary, timeout: 45_000,
  }, async (t) => {
    const { node, owner, rust } = await fixture(t, (config) => Object.assign(config.features, changes));
    const fields = [
      "skillAuthoring", "skillReview", "skillReviewSteps", "skillsLibrary", "browser", "sharedComputers",
      "claudeUserMcp", "continueAfterLimit", "claudeUserSkills", "autoRecall", "roomMemoryCapture",
      "parallelRoomJobs", "savedSteps", "skillBurger", "usbPhoneTakeover",
    ];
    const select = ({ features }) => Object.fromEntries(fields.map((key) => [key, features[key]]));
    const expected = select(await readOwnerConfig(node.info.url, owner));
    assert.equal(expected.skillReviewSteps, reviewSteps);
    for (const [key, value] of Object.entries(changes)) {
      if (key !== "skillReviewSteps") assert.equal(expected[key], value);
    }
    assert.deepEqual(select(await readOwnerConfig(rust, owner)), expected);
  });
}

test("a stale isolated Claude catalog publishes one startup config event", {
  skip: !binary, timeout: 45_000,
}, async (t) => {
  const path = "providers/engine-models/fixture-Claude.json";
  const configure = (config) => { config.instances = { "fixture-Claude": config.instances.claude }; };
  const build = JSON.parse(await readFile(upstreamPath("package.json"), "utf8")).version;
  const warm = await fixture(t, configure, undefined, { path, initialCatalog: { ...stale, build, checkedAt: Date.now() } });
  const cold = await fixture(t, configure, undefined, { path });
  await waitFor(async () => (await cache(cold.root, path)).default !== stale.default, 3_000);
  const [nodeWarm, nodeCold, rustWarm, rustCold] = await Promise.all([
    replay(warm.node.info.url), replay(cold.node.info.url), replay(warm.rust), replay(cold.rust),
  ]);
  t.diagnostic(JSON.stringify({ nodeWarm, nodeCold, rustWarm, rustCold }));
  assert.deepEqual(nodeWarm, []);
  assert.deepEqual(nodeCold, [{ kind: "config", seq: 1 }]);
  assert.deepEqual(rustWarm, nodeWarm);
  assert.deepEqual(rustCold, nodeCold);
});

for (const [name, features, mode] of [
  ["the library is off", { skillsLibrary: false, shareLearnedSkills: "auto" }, "off"],
  ["the library has no saved mode", { skillsLibrary: true }, "ask"],
  ["the saved mode is automatic", { skillsLibrary: true, shareLearnedSkills: "auto" }, "auto"],
  ["the saved mode is invalid", { skillsLibrary: true, shareLearnedSkills: "invalid" }, "ask"],
]) {
  test(`standalone skill sharing config matches pinned Node when ${name}`, {
    skip: !binary, timeout: 45_000,
  }, async (t) => {
    const { node, owner, rust } = await fixture(t, (config) => Object.assign(config.features, features));
    const status = (config) => config.features.shareLearnedSkills;
    const expected = status(await readOwnerConfig(node.info.url, owner));
    assert.equal(expected, mode);
    assert.equal(status(await readOwnerConfig(rust, owner)), expected);
  });
}

for (const [name, mode, listed] of [
  ["lists its models", "happy", "openai/gpt-4o,ollama-cloud/glm-5.2"],
  ["sends its list in omp pieces", "omp-chunk", "openai/gpt-4o"],
  ["lists none", "no-models", ""],
  ["is not installed", null, ""],
]) {
  test(`a stale Pi catalog refreshes at startup like pinned Node when Pi ${name}`, {
    skip: !binary, timeout: 45_000,
  }, async (t) => {
    const path = "providers/engine-models/fixture-Pi.json";
    const tools = await mkdtemp(join(tmpdir(), "omb-fake-pi-"));
    t.after(() => removeTempDir(tools));
    const cli = join(tools, "pi");
    await writeFile(cli, `#!/bin/sh\nFAKE_PI_MODE=${mode} FAKE_PI_MODELS=${listed} exec ${JSON.stringify(process.execPath)} ${
      JSON.stringify(upstreamPath("server/testing/fake-pi-cli.ts"))} "$@"\n`, { mode: 0o700 });
    const configure = (config) => {
      config.instances = { "fixture-Pi": { driver: "piAgent", config: { cli: mode ? cli : join(tools, "missing") } } };
    };
    const initialCatalog = { ...stale, checkedAt: 1 };
    const { node, root, rust } = await fixture(t, configure, undefined, { path, initialCatalog });
    const refreshed = (directory) => waitFor(async () => (await cache(directory, path)).checkedAt !== 1, 20_000);
    await Promise.all([refreshed(node.info.dataDir), refreshed(root)]);
    const published = (base) => waitFor(async () => {
      const events = await replay(base);
      return events.length > 0 && events;
    }, 3_000).catch(() => replay(base));
    const [nodeEvents, rustEvents] = await Promise.all([published(node.info.url), published(rust)]);
    const saved = async (directory) => {
      const { build: _build, checkedAt, ...rest } = await cache(directory, path);
      return { ...rest, confirmed: checkedAt !== 0 };
    };
    const expected = await saved(node.info.dataDir);
    t.diagnostic(JSON.stringify({ nodeEvents, rustEvents, expected }));
    assert.deepEqual(nodeEvents, [{ kind: "config", seq: 1 }]);
    assert.deepEqual(rustEvents, nodeEvents);
    assert.deepEqual(await saved(root), expected);
  });
}

const kimiConfig = `default_model = "kimi-code/kimi-for-coding"
[models."kimi-code/kimi-for-coding"]
name = "duplicate of a bundled model"
[models.fixture-own]
name = "Fixture own model"
[model.ollama/qwen]
[models."bad slug!"]
[providers.x]
name = "not a model"
[models.fixture-plain]
`;

for (const [name, config] of [["has no config.toml", null], ["names its own models", kimiConfig]]) {
  test(`a stale Kimi catalog refreshes at startup like pinned Node when Kimi ${name}`, {
    skip: !binary, timeout: 45_000,
  }, async (t) => {
    const path = "providers/engine-models/fixture-Kimi.json";
    const kimiHome = await mkdtemp(join(tmpdir(), "omb-kimi-home-"));
    t.after(() => removeTempDir(kimiHome));
    if (config) await writeFile(join(kimiHome, "config.toml"), config);
    const configure = (settings) => { settings.instances = { "fixture-Kimi": { driver: "kimiAgent" } }; };
    const initialCatalog = { ...stale, checkedAt: 1 };
    const { node, root, rust } = await fixture(t, (settings) => {
      configure(settings);
    }, { KIMI_CODE_HOME: kimiHome }, { path, initialCatalog, nodeFiles: config ? { ".kimi-code/config.toml": config } : {} });
    const refreshed = (directory) => waitFor(async () => (await cache(directory, path)).checkedAt !== 1, 20_000);
    await Promise.all([refreshed(node.info.dataDir), refreshed(root)]);
    const published = (base) => waitFor(async () => {
      const events = await replay(base);
      return events.length > 0 && events;
    }, 3_000).catch(() => replay(base));
    const [nodeEvents, rustEvents] = await Promise.all([published(node.info.url), published(rust)]);
    const saved = async (directory) => {
      const { build: _build, checkedAt, ...rest } = await cache(directory, path);
      return { ...rest, confirmed: checkedAt !== 0 };
    };
    const expected = await saved(node.info.dataDir);
    t.diagnostic(JSON.stringify({ nodeEvents, rustEvents, expected }));
    assert.deepEqual(nodeEvents, [{ kind: "config", seq: 1 }]);
    assert.deepEqual(rustEvents, nodeEvents);
    assert.deepEqual(await saved(root), expected);
  });
}

const qwenSettings = (providers) => JSON.stringify({ providerProtocol: { proxy: "openai", odd: 7 }, modelProviders: providers });
for (const [name, settings] of [
  ["has no settings", null],
  ["names models", qwenSettings({
    openai: [
      { id: "gpt-x", name: "Fixture GPT" }, { id: "gpt-x", name: "Fixture GPT" },
      { id: "same", name: "First", baseUrl: "https://user:secret@example.test/v1?key=1#frag" },
      { id: "same", name: "Second", envKey: "FIXTURE_KEY" },
      { id: "pic", imageOnly: true }, { id: " " }, { id: 3 }, { id: "bad-url", baseUrl: 5 },
    ],
    proxy: [{ id: "routed", name: "Provider routed" }],
    odd: [{ id: "ignored" }],
    unknown: [{ id: "ignored" }],
    anthropic: [{ id: "claude-x" }],
  })],
  ["names an unreachable endpoint", qwenSettings({ openai: [{ id: "broken", baseUrl: "not a url" }] })],
]) {
  test(`a stale Qwen catalog refreshes at startup like pinned Node when Qwen ${name}`, {
    skip: !binary, timeout: 45_000,
  }, async (t) => {
    const path = "providers/engine-models/fixture-Qwen.json";
    const home = await mkdtemp(join(tmpdir(), "omb-qwen-home-"));
    t.after(() => removeTempDir(home));
    if (settings) {
      await mkdir(join(home, ".qwen"));
      await writeFile(join(home, ".qwen", "settings.json"), settings);
    }
    const initialCatalog = { ...stale, checkedAt: 1 };
    const { node, root, rust } = await fixture(t, (config) => {
      config.instances = { "fixture-Qwen": { driver: "qwenAgent" } };
    }, { HOME: home }, { path, initialCatalog, nodeFiles: settings ? { ".qwen/settings.json": settings } : {} });
    const refreshed = (directory) => waitFor(async () => (await cache(directory, path)).checkedAt !== 1, 20_000);
    await Promise.all([refreshed(node.info.dataDir), refreshed(root)]);
    const published = (base) => waitFor(async () => {
      const events = await replay(base);
      return events.length > 0 && events;
    }, 3_000).catch(() => replay(base));
    const [nodeEvents, rustEvents] = await Promise.all([published(node.info.url), published(rust)]);
    const saved = async (directory) => {
      const { build: _build, checkedAt, ...rest } = await cache(directory, path);
      return { ...rest, confirmed: checkedAt !== 0 };
    };
    const expected = await saved(node.info.dataDir);
    t.diagnostic(JSON.stringify({ nodeEvents, rustEvents, expected }));
    assert.deepEqual(nodeEvents, [{ kind: "config", seq: 1 }]);
    assert.deepEqual(rustEvents, nodeEvents);
    assert.deepEqual(await saved(root), expected);
  });
}

test("a stale catalog of a Cline nobody set up refreshes at startup like pinned Node", {
  skip: !binary, timeout: 45_000,
}, async (t) => {
  const path = "providers/engine-models/fixture-Cline.json";
  const initialCatalog = { ...stale, checkedAt: 1 };
  const { node, root, rust } = await fixture(t, (config) => {
    config.instances = { "fixture-Cline": { driver: "clineAgent" } };
  }, undefined, { path, initialCatalog });
  const refreshed = (directory) => waitFor(async () => (await cache(directory, path)).checkedAt !== 1, 20_000);
  await Promise.all([refreshed(node.info.dataDir), refreshed(root)]);
  const published = (base) => waitFor(async () => {
    const events = await replay(base);
    return events.length > 0 && events;
  }, 3_000).catch(() => replay(base));
  const [nodeEvents, rustEvents] = await Promise.all([published(node.info.url), published(rust)]);
  const saved = async (directory) => {
    const { build: _build, checkedAt, ...rest } = await cache(directory, path);
    return { ...rest, confirmed: checkedAt !== 0 };
  };
  const expected = await saved(node.info.dataDir);
  t.diagnostic(JSON.stringify({ nodeEvents, rustEvents, expected }));
  assert.deepEqual(nodeEvents, [{ kind: "config", seq: 1 }]);
  assert.deepEqual(rustEvents, nodeEvents);
  assert.deepEqual(await saved(root), expected);
});

test("a stale catalog of a Droid that is not installed stays for the next start like pinned Node", {
  skip: !binary, timeout: 45_000,
}, async (t) => {
  const path = "providers/engine-models/fixture-Droid.json";
  const initialCatalog = { ...stale, checkedAt: 1 };
  const { node, root, rust } = await fixture(t, (config) => {
    config.instances = { "fixture-Droid": { driver: "droidAgent", config: { cli: "/nonexistent/droid" } } };
  }, undefined, { path, initialCatalog });
  const refreshed = (directory) => waitFor(async () => (await cache(directory, path)).checkedAt !== 1, 20_000);
  await Promise.all([refreshed(node.info.dataDir), refreshed(root)]);
  const published = (base) => waitFor(async () => {
    const events = await replay(base);
    return events.length > 0 && events;
  }, 3_000).catch(() => replay(base));
  const [nodeEvents, rustEvents] = await Promise.all([published(node.info.url), published(rust)]);
  const saved = async (directory) => {
    const { build: _build, checkedAt, ...rest } = await cache(directory, path);
    return { ...rest, confirmed: checkedAt !== 0 };
  };
  const expected = await saved(node.info.dataDir);
  t.diagnostic(JSON.stringify({ nodeEvents, rustEvents, expected }));
  assert.deepEqual(nodeEvents, [{ kind: "config", seq: 1 }]);
  assert.deepEqual(rustEvents, nodeEvents);
  assert.deepEqual(await saved(root), expected);
});

const droidHelp = [
  "Usage: droid exec [options] [prompt]",
  "",
  "Options:",
  "  -o, --output-format <format>  Output format",
  "",
  "Available Models:",
  "  claude-opus-5        Claude Opus 5 (default)",
  "  gpt-5.6-sol          GPT-5.6 Sol",
  "  glm-5.2              GLM: five",
  "  gpt-5.6-sol          Duplicate id",
  "  not a row",
  "  kimi-k3     Kimi K3  ",
  "",
  "Model details:",
  "  - Claude Opus 5: supports reasoning: Yes; supported: [off, low, medium, high, xhigh]; default: high",
  "  - GPT-5.6 Sol: supports reasoning: No; supported: []; default: none",
  "  - GLM: five: supports reasoning: Yes; supported: [ , low,]; default: low",
  "  - Kimi K3: supports reasoning: Yes; supported: []; default: none",
  "",
  "Other:",
  "  claude-haiku-4-5  Not listed",
  "",
].join("\n");
const droidSettings = JSON.stringify({
  customModels: [
    { id: "custom:openmausbot-ollama-x", model: "x" },
    { id: "custom:mine", displayName: "Mine", model: "m" },
    { model: "only-model" },
    { displayName: "nameless" },
    { id: "claude-opus-5", displayName: "Custom Opus" },
    7,
  ],
  modelFavorites: ["gpt-5.6-sol", "custom:mine", "gpt-5.6-sol"],
  sessionDefaultSettings: { model: "gpt-5.6-sol" },
});
const droidWatched = [
  "KIMI_DISABLE_TELEMETRY", "GEMINI_TELEMETRY_ENABLED", "QWEN_TELEMETRY_ENABLED", "QWEN_USAGE_STATISTICS_ENABLED",
  "FACTORY_API_KEY", "OPENAI_API_KEY", "ANTHROPIC_API_KEY", "OMB_CLOUD_TOKEN", "XAI_API_KEY",
];

const droidScript = (spec) => `#!${process.execPath}
const fs = require("fs");
const spec = ${JSON.stringify(spec)};
const argv = process.argv.slice(2);
if (spec.gate) fs.closeSync(fs.openSync(spec.gate, "r"));
if (argv[0] !== "exec") { console.log("1.0.0"); process.exit(0); }
let grandchild = null;
if (spec.hang) grandchild = require("child_process").spawn(process.execPath, ["-e", "setInterval(() => {}, 1000)"], { stdio: "ignore" }).pid;
const env = Object.fromEntries(${JSON.stringify(droidWatched)}.map((name) => [name, process.env[name] ?? null]));
fs.writeFileSync(process.env.HOME + "/droid-call.json", JSON.stringify({ argv, pid: process.pid, grandchild, env }));
if (spec.stderr) process.stderr.write(spec.stderr);
if (spec.flood) {
  const chunk = "x".repeat(65536);
  let sent = 0;
  const pump = () => {
    while (sent < spec.flood) {
      sent += chunk.length;
      if (!process.stdout.write(chunk)) return void process.stdout.once("drain", pump);
    }
    process.exit(spec.code ?? 0);
  };
  pump();
} else {
  process.stdout.write(spec.stdout ?? "", () => {
    if (spec.hang) setInterval(() => {}, 1000);
    else process.exit(spec.code ?? 0);
  });
}
`;

const alive = (pid) => {
  try { process.kill(pid, 0); return true; } catch { return false; }
};

async function droidStartup(t, { spec, settings, usageData = true, initialCatalog = { ...stale, checkedAt: 1 }, unchanged = false, installed = true, wait = 20_000 }) {
  const path = "providers/engine-models/fixture-Droid.json";
  const bin = await mkdtemp(join(tmpdir(), "omb-droid-bin-"));
  const home = await mkdtemp(join(tmpdir(), "omb-droid-home-"));
  t.after(() => Promise.all([removeTempDir(bin), removeTempDir(home)]));
  const cli = installed ? join(bin, "droid") : join(bin, "missing", "droid");
  if (installed) await writeFile(cli, droidScript(spec), { mode: 0o700 });
  if (settings !== undefined) {
    await mkdir(join(home, ".factory"));
    await writeFile(join(home, ".factory", "settings.json"), settings);
  }
  const { node, root, rust } = await fixture(t, (config) => {
    config.instances = { "fixture-Droid": { driver: "droidAgent", config: { cli } } };
    if (!usageData) config.privacy = { usageData: false };
  }, { HOME: home, OPENAI_API_KEY: "sk-fixture", ANTHROPIC_API_KEY: "sk-fixture", XAI_API_KEY: "xai-fixture", OMB_CLOUD_TOKEN: "fixture" },
  { path, initialCatalog, nodeFiles: settings === undefined ? {} : { ".factory/settings.json": settings } });
  const published = (base) => waitFor(async () => {
    const events = await replay(base);
    return events.length > 0 && events;
  }, wait);
  const [nodeEvents, rustEvents] = await Promise.all([published(node.info.url), published(rust)]);
  if (!unchanged) {
    const refreshed = (directory) => waitFor(async () => (await cache(directory, path)).checkedAt !== initialCatalog.checkedAt, wait);
    await Promise.all([refreshed(node.info.dataDir), refreshed(root)]);
  }
  const saved = async (directory) => {
    const { build: _build, checkedAt, ...rest } = await cache(directory, path);
    return { ...rest, confirmed: checkedAt !== 0 };
  };
  const calls = async (directory) => {
    try { return JSON.parse(await readFile(join(directory, "droid-call.json"), "utf8")); } catch { return null; }
  };
  const [nodeCall, rustCall] = await Promise.all([calls(node.info.dataDir), calls(home)]);
  t.after(() => {
    for (const call of [nodeCall]) for (const pid of [call?.pid, call?.grandchild].filter(Boolean)) try { process.kill(pid, "SIGKILL"); } catch {}
  });
  const expected = await saved(node.info.dataDir);
  t.diagnostic(JSON.stringify({ nodeEvents, rustEvents, expected, nodeCall, rustCall }));
  assert.deepEqual(nodeEvents, [{ kind: "config", seq: 1 }]);
  assert.deepEqual(rustEvents, nodeEvents);
  assert.deepEqual(await saved(root), expected);
  assert.equal(Boolean(rustCall), Boolean(nodeCall));
  if (nodeCall) {
    assert.deepEqual(rustCall.argv, nodeCall.argv);
    assert.deepEqual(rustCall.env, nodeCall.env);
    if (!usageData) assert.equal(rustCall.env.KIMI_DISABLE_TELEMETRY, "1");
    assert.equal(rustCall.env.OPENAI_API_KEY, null);
    assert.equal(rustCall.env.OMB_CLOUD_TOKEN, null);
  }
  if (rustCall) {
    for (const pid of [rustCall.pid, rustCall.grandchild].filter(Boolean)) {
      await waitFor(() => !alive(pid), 5_000).catch(() => assert.fail(`pid ${pid} of the Droid CLI is still running`));
    }
  }
  return { expected, call: rustCall };
}

for (const [name, options] of [
  ["lists its models and settings.json adds its own", { spec: { stdout: droidHelp }, settings: droidSettings, usageData: false }],
  ["lists its models in a CRLF help and has no settings.json", { spec: { stdout: droidHelp.replaceAll("\n", "\r\n") } }],
  ["names a default that is not listed", { spec: { stdout: droidHelp }, settings: JSON.stringify({ sessionDefaultSettings: { model: "nope" }, customModels: null, modelFavorites: null }) }],
  ["prints no model list", { spec: { stdout: "Usage: droid exec\n\nOptions:\n  --help\n" } }],
  ["prints its models on stderr only", { spec: { stderr: droidHelp } }],
  ["prints nothing", { spec: {} }],
  ["fails after printing its models", { spec: { stdout: droidHelp, code: 3 }, settings: droidSettings }],
  ["has a settings.json that is not JSON", { spec: { stdout: droidHelp }, settings: "{" }],
  ["has a settings.json that is null", { spec: { stdout: droidHelp }, settings: "null" }],
  ["has a settings.json whose custom models are not a list", { spec: { stdout: droidHelp }, settings: JSON.stringify({ customModels: { id: "x" } }) }],
  ["has a custom model whose id is a number", { spec: { stdout: droidHelp }, settings: JSON.stringify({ customModels: [{ id: 5 }] }) }],
  ["has favorites that are not a list", { spec: { stdout: droidHelp }, settings: JSON.stringify({ modelFavorites: "x" }) }],
  ["has a custom model whose name is not text", { spec: { stdout: droidHelp }, settings: JSON.stringify({ customModels: [{ model: 5 }] }), unchanged: true }],
  ["prints more than a megabyte", { spec: { stdout: droidHelp, flood: 3 * 1024 * 1024 } }],
  ["fails and has no saved list", { spec: { stdout: droidHelp, code: 1 }, initialCatalog: {} }],
  ["is not installed and has no saved list", { installed: false, initialCatalog: {} }],
]) {
  test(`a stale Droid catalog refreshes at startup like pinned Node when Droid ${name}`, {
    skip: !binary, timeout: 60_000,
  }, async (t) => {
    await droidStartup(t, options);
  });
}

test("a stale Droid catalog refreshes at startup like pinned Node when Droid never answers", {
  skip: !binary, timeout: 90_000,
}, async (t) => {
  await droidStartup(t, { spec: { stdout: droidHelp, hang: true }, wait: 40_000 });
});

const hermesScript = `#!${process.execPath}
const fs = require("fs");
if (process.argv[2] === "acp") fs.writeFileSync(process.env.HOME + "/hermes-acp-called", "");
console.log("1.0.0");
`;

const hermesAcpScript = (models, { refuse = false, leave = false } = {}) => `#!${process.execPath}
const fs = require("fs");
const log = process.env.HOME + "/hermes-acp-log";
require("readline").createInterface({ input: process.stdin }).on("line", (line) => {
  fs.appendFileSync(log, line.split(process.env.HOME).join("<home>") + "\\n");
  const { id, method } = JSON.parse(line);
  if (${leave}) process.exit(0);
  if (${refuse}) return process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id, error: { code: -1, message: "no" } }) + "\\n");
  const result = method === "initialize" ? { protocolVersion: 1 } : { sessionId: "s", models: { availableModels: ${JSON.stringify(models)} } };
  process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id, result }) + "\\n");
});
`;

async function hermesStartup(t, { config, env: dotenv, installed = true, script = hermesScript, acp = false }) {
  const path = "providers/engine-models/fixture-Hermes.json";
  const bin = await mkdtemp(join(tmpdir(), "omb-hermes-bin-"));
  const home = await mkdtemp(join(tmpdir(), "omb-hermes-home-"));
  t.after(() => Promise.all([removeTempDir(bin), removeTempDir(home)]));
  const cli = installed ? join(bin, "hermes") : join(bin, "missing", "hermes");
  if (installed) await writeFile(cli, script, { mode: 0o700 });
  const files = { ...(config === undefined ? {} : { "config.yaml": config }), ...(dotenv === undefined ? {} : { ".env": dotenv }) };
  await mkdir(join(home, ".hermes"));
  for (const [name, text] of Object.entries(files)) await writeFile(join(home, ".hermes", name), text);
  const { node, root, rust } = await fixture(t, (settings) => {
    settings.instances = { "fixture-Hermes": { driver: "hermesAgent", config: { cli } } };
  }, { HOME: home, HERMES_HOME: join(home, ".hermes") }, {
    path, initialCatalog: { ...stale, checkedAt: 1 },
    nodeFiles: Object.fromEntries(Object.entries(files).map(([name, text]) => [`.hermes/${name}`, text])),
  });
  const refreshed = (directory) => waitFor(async () => (await cache(directory, path)).checkedAt !== 1, 20_000);
  await Promise.all([refreshed(node.info.dataDir), refreshed(root)]);
  const published = (base) => waitFor(async () => {
    const events = await replay(base);
    return events.length > 0 && events;
  }, 3_000).catch(() => replay(base));
  const [nodeEvents, rustEvents] = await Promise.all([published(node.info.url), published(rust)]);
  const saved = async (directory) => {
    const { build: _build, checkedAt, ...rest } = await cache(directory, path);
    return { ...rest, confirmed: checkedAt !== 0 };
  };
  const expected = await saved(node.info.dataDir);
  t.diagnostic(JSON.stringify({ nodeEvents, rustEvents, expected }));
  assert.deepEqual(nodeEvents, [{ kind: "config", seq: 1 }]);
  assert.deepEqual(rustEvents, nodeEvents);
  assert.deepEqual(await saved(root), expected);
  if (acp) {
    const asked = (directory) => readFile(join(directory, "hermes-acp-log"), "utf8");
    assert.match(await asked(node.info.dataDir), /"method":"initialize"/);
    assert.equal(await asked(home), await asked(node.info.dataDir));
    return expected;
  }
  for (const directory of [node.info.dataDir, home]) {
    await assert.rejects(readFile(join(directory, "hermes-acp-called")), { code: "ENOENT" });
  }
}

for (const [name, options] of [
  ["has no config", {}],
  ["is not installed", { installed: false }],
  ["names a model of its own custom provider", { config: "model:\n  default: llama3\n  provider: 'custom:lab'\n" }],
  ["names a local provider with a hosted key beside it", { config: "model: llama3\nprovider: custom\n", env: "OPENROUTER_API_KEY=sk-fixture\n" }],
  ["has hosted keys that are commented out or empty", { env: "# OPENROUTER_API_KEY=sk-fixture\nGLM_API_KEY=\nexport ZAI_API_KEY=''\nZ_AI_API_KEY= # none\n" }],
  ["names Ollama without an address", { config: "model:\n  default: llama3\n  provider: ollama\n" }],
  ["names Ollama at another address", { config: "model:\n  default: llama3\n  provider: ollama\n  base_url: http://example.test:11434/v1\n" }],
  ["names Ollama at its own address under providers", { config: "provider: ollama\nmodel: llama3\nproviders:\n  ollama:\n    base_url: http://localhost:11434\n" }],
  ["names LM Studio in a nested model", { config: "model:\n  model:\n    default: m\n    provider: lmstudio\n" }],
  ["lets a nested provider fill an automatic one", { config: "model:\n  provider: auto\n  default:\n    model: m\n    provider: vllm\n" }],
  ["has an empty config", { config: "" }],
  ["has a config that is a list", { config: "- a\n- b\n" }],
  ["has a model that is a number", { config: "model: 5\nprovider: openrouter\n" }],
  ["has a model that is a quoted text and no provider of its own", { config: "model: ' '\n" }],
]) {
  test(`a stale Hermes catalog refreshes at startup like pinned Node when Hermes ${name}`, {
    skip: !binary, timeout: 60_000,
  }, async (t) => {
    await hermesStartup(t, options);
  });
}

const hermesModels = [{ modelId: "fixture/one", name: " One " }, { modelId: "fixture/two" }, { modelId: "hermes-default", name: "dup" }, { modelId: "", name: "none" }, { name: "no id" }];
for (const [name, options] of [
  ["names a hosted model", { config: "model:\n  default: gpt-fixture\n  provider: openrouter\n" }],
  ["has a hosted key and no config", { env: "OPENROUTER_API_KEY=sk-fixture\n" }],
  ["names a hosted model and its models are an empty list", { config: "model: gpt-fixture\nprovider: openrouter\n", models: [] }],
  ["names a hosted model and refuses to start", { config: "model: gpt-fixture\nprovider: openrouter\n", acpOptions: { refuse: true } }],
  ["names a hosted model and exits at once", { config: "model: gpt-fixture\nprovider: openrouter\n", acpOptions: { leave: true } }],
]) {
  test(`a stale Hermes catalog reads the models of the account like pinned Node when Hermes ${name}`, {
    skip: !binary, timeout: 60_000,
  }, async (t) => {
    const { models = hermesModels, acpOptions, ...rest } = options;
    const saved = await hermesStartup(t, { ...rest, script: hermesAcpScript(models, acpOptions), acp: true });
    assert.ok(saved.options.some((option) => option.id === "hermes-default"), JSON.stringify(saved));
  });
}

const grokConfig = `[models]
default = "fixture-own"
[model.fixture-own]
name = "Fixture \\"own\\" model"
[model."quoted.id"]
[model.bad/slug]
[other]
default = "ignored"
[model.grok-4]
name = "duplicate"
`;

for (const [name, config] of [["has no config.toml", null], ["names its own models", grokConfig]]) {
  test(`a stale Grok catalog refreshes at startup like pinned Node when Grok ${name}`, {
    skip: !binary, timeout: 45_000,
  }, async (t) => {
    const path = "providers/engine-models/fixture-Grok.json";
    const grokHome = await mkdtemp(join(tmpdir(), "omb-grok-home-"));
    t.after(() => removeTempDir(grokHome));
    if (config) await writeFile(join(grokHome, "config.toml"), config);
    const { node, root, rust } = await fixture(t, (settings) => {
      settings.instances = { "fixture-Grok": { driver: "grokAgent" } };
    }, { GROK_HOME: grokHome }, { path, initialCatalog: { ...stale, checkedAt: 1 }, nodeFiles: config ? { ".grok/config.toml": config } : {} });
    const refreshed = (directory) => waitFor(async () => (await cache(directory, path)).checkedAt !== 1, 20_000);
    await Promise.all([refreshed(node.info.dataDir), refreshed(root)]);
    const published = (base) => waitFor(async () => {
      const events = await replay(base);
      return events.length > 0 && events;
    }, 3_000).catch(() => replay(base));
    const [nodeEvents, rustEvents] = await Promise.all([published(node.info.url), published(rust)]);
    const saved = async (directory) => {
      const { build: _build, checkedAt, ...rest } = await cache(directory, path);
      return { ...rest, confirmed: checkedAt !== 0 };
    };
    const expected = await saved(node.info.dataDir);
    t.diagnostic(JSON.stringify({ nodeEvents, rustEvents, expected }));
    assert.deepEqual(nodeEvents, [{ kind: "config", seq: 1 }]);
    assert.deepEqual(rustEvents, nodeEvents);
    assert.deepEqual(await saved(root), expected);
  });
}

for (const initialCatalog of [{ ...stale, checkedAt: 1 }]) {
  test(`a signed-out Grok Build ${initialCatalog ? "keeps its saved list" : "saves its bundled list"} at startup like pinned Node`, {
    skip: !binary, timeout: 45_000,
  }, async (t) => {
    const path = "providers/engine-models/fixture-GrokBuild.json";
    const { node, root, rust } = await fixture(t, (config) => {
      config.instances = { "fixture-GrokBuild": { driver: "grokBuild" } };
    }, undefined, { path, ...(initialCatalog ? { initialCatalog } : {}) });
    const refreshed = (directory) => waitFor(async () => {
      try { return (await cache(directory, path)).checkedAt !== 1; } catch { return false; }
    }, 20_000);
    await Promise.all([refreshed(node.info.dataDir), refreshed(root)]);
    const published = (base) => waitFor(async () => {
      const events = await replay(base);
      return events.length > 0 && events;
    }, 3_000).catch(() => replay(base));
    const [nodeEvents, rustEvents] = await Promise.all([published(node.info.url), published(rust)]);
    const saved = async (directory) => {
      const { build: _build, checkedAt, ...rest } = await cache(directory, path);
      return { ...rest, confirmed: checkedAt !== 0 };
    };
    const expected = await saved(node.info.dataDir);
    t.diagnostic(JSON.stringify({ nodeEvents, rustEvents, expected }));
    assert.deepEqual(rustEvents, nodeEvents);
    assert.deepEqual(await saved(root), expected);
  });
}

test("a stale catalog of a Claude that needs an API key it lacks refreshes at startup like pinned Node", {
  skip: !binary, timeout: 45_000,
}, async (t) => {
  const path = "providers/engine-models/fixture-ClaudeApi.json";
  const { node, root, rust } = await fixture(t, (config) => {
    config.instances = { "fixture-ClaudeApi": { ...config.instances.claude, hidden: true, config: { ...config.instances.claude.config, requireApiKey: true } } };
  }, undefined, { path, initialCatalog: { ...stale, checkedAt: 1 } });
  const refreshed = (directory) => waitFor(async () => (await cache(directory, path)).checkedAt !== 1, 20_000);
  await Promise.all([refreshed(node.info.dataDir), refreshed(root)]);
  const published = (base) => waitFor(async () => {
    const events = await replay(base);
    return events.length > 0 && events;
  }, 3_000).catch(() => replay(base));
  const [nodeEvents, rustEvents] = await Promise.all([published(node.info.url), published(rust)]);
  const saved = async (directory) => {
    const { build: _build, checkedAt, ...rest } = await cache(directory, path);
    return { ...rest, confirmed: checkedAt !== 0 };
  };
  const expected = await saved(node.info.dataDir);
  t.diagnostic(JSON.stringify({ nodeEvents, rustEvents, expected }));
  assert.deepEqual(rustEvents, nodeEvents);
  assert.deepEqual(await saved(root), expected);
});

/** Holds the CLI scripts that open `path` until `release`, which stays in force for later runs. */
function cliGate(t, root) {
  const path = join(root, "cli-gate");
  execFileSync("mkfifo", [path]);
  let gate;
  t.after(() => gate?.close());
  return { path, release: async () => { gate = await open(path, "r+"); } };
}

/** How many startup `config` frames a server publishes before and after it announces its port. */
async function startupFrames(t, command, args, options, input, release) {
  const child = spawn(command, args, { ...options, stdio: ["pipe", "pipe", "inherit"] });
  t.after(() => waitForExit(child, { signal: "SIGTERM" }));
  child.stdin.end(input);
  const lines = createInterface({ input: child.stdout });
  t.after(() => lines.close());
  const url = await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("no announcement")), 30_000);
    lines.on("line", (line) => {
      const announced = /^openmausbot server on (http:\/\/127\.0\.0\.1:[1-9]\d*)/.exec(line);
      if (announced) { clearTimeout(timer); resolve(announced[1]); }
    });
    child.once("exit", (code, signal) => reject(new Error(`exited before listening: ${code ?? signal}`)));
  });
  const response = await fetch(url + "/api/bots", { signal: AbortSignal.timeout(5_000) });
  assert.equal(response.status, 200);
  const { cursor } = await response.json();
  const [epoch, before] = cursor.split(":");
  await release?.();
  const stream = await openSse(`${url}/api/events?frames=thread&since=${encodeURIComponent(epoch + ":0")}`);
  try {
    // Only a window can show that no further frame comes.
    await new Promise((resolve) => setTimeout(resolve, 4_000));
    const numbers = stream.frames.filter(({ kind }) => kind === "config").map(({ seq }) => seq);
    return {
      before: numbers.filter((seq) => seq <= Number(before)).length,
      after: numbers.filter((seq) => seq > Number(before)).length,
    };
  } finally {
    stream.close();
  }
}

for (const [name, seed, installed] of [
  ["no engine is installed", "seed-message-pin-inline", false],
  ["a configured Claude is installed", "seed-switched-inline", true],
]) {
  test(`startup config frames arrive on the same side of the announcement as pinned Node when ${name}`, {
    skip: !binary || process.platform === "win32", timeout: 60_000,
  }, async (t) => {
    const roots = await Promise.all(["node", "rust"].map((side) => mkdtemp(join(tmpdir(), `omb-startup-order-${side}-`))));
    const [nodeRoot, rustRoot] = roots;
    execFileSync(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), rustRoot, seed, randomUUID()], {
      env: { HOME: rustRoot, OMB_DATA_DIR: rustRoot, OMB_THREAD_ROWS: "off", PATH: dirname(process.execPath) },
      timeout: 15_000,
    });
    copyVerificationWorkspace(rustRoot, nodeRoot);
    const environmentId = randomUUID();
    const gates = installed ? roots.map((root) => cliGate(t, root)) : [];
    for (const [index, root] of roots.entries()) {
      await writeFile(join(root, "environment-id"), environmentId);
      if (!installed) continue;
      const cli = join(root, "claude");
      const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
      await writeFile(cli, `#!/bin/sh\n: < ${quote(gates[index].path)}\nexec ${quote(process.execPath)} ${quote(upstreamPath("server/testing/fake-claude-cli.ts"))} "$@"\n`, { mode: 0o700 });
      await writeFile(join(root, "config.json"), JSON.stringify({ instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } } }));
    }
    // Node's OpenCode read runs git before it looks for OpenCode, so git must not be found either.
    const PATH = "/nonexistent";
    const nodeEnv = {
      ...verificationServerEnvironment({ OMB_VERIFY_LOOPBACK_ONLY: "1", OMB_DEV_TRUST_LOCAL_BROWSER: "0" }, nodeRoot, await freePortBlock([0, 1])),
      PATH,
    };
    await mkdir(nodeEnv.TMPDIR, { recursive: true });
    const node = await startupFrames(t, process.execPath, verificationServerArgs(nodeEnv, upstreamPath(".")), { cwd: upstreamPath("."), env: nodeEnv }, "", gates[0]?.release);
    const rust = await startupFrames(t, binary, [], {
      env: { OMB_DESKTOP_PARENT: "1", OMB_DATA_DIR: rustRoot, HOME: rustRoot, PATH, OMB_CLAUDE_DISPATCH: "1" },
    }, JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: randomBytes(32).toString("base64url") }) + "\n", gates[1]?.release);
    t.diagnostic(JSON.stringify({ node, rust }));
    assert.equal(rust.after, node.after, JSON.stringify({ node, rust }));
    assert.equal(rust.after > 0, installed, JSON.stringify({ node, rust }));
    assert.ok(rust.before > 0, JSON.stringify({ node, rust }));
    t.after(() => Promise.all(roots.map(removeTempDir)));
  });
}

test("startup config frames of an installed Droid arrive on the same side of the announcement as pinned Node", {
  skip: !binary || process.platform === "win32", timeout: 60_000,
}, async (t) => {
  const roots = await Promise.all(["node", "rust"].map((side) => mkdtemp(join(tmpdir(), `omb-startup-droid-${side}-`))));
  t.after(() => Promise.all(roots.map(removeTempDir)));
  const [nodeRoot, rustRoot] = roots;
  execFileSync(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), rustRoot, "seed-message-pin-inline", randomUUID()], {
    env: { HOME: rustRoot, OMB_DATA_DIR: rustRoot, OMB_THREAD_ROWS: "off", PATH: dirname(process.execPath) },
    timeout: 15_000,
  });
  copyVerificationWorkspace(rustRoot, nodeRoot);
  const environmentId = randomUUID();
  const gates = roots.map((root) => cliGate(t, root));
  for (const [index, root] of roots.entries()) {
    const cli = join(root, "droid");
    await writeFile(cli, droidScript({ stdout: droidHelp, gate: gates[index].path }), { mode: 0o700 });
    await writeFile(join(root, "environment-id"), environmentId);
    await writeFile(join(root, "config.json"), JSON.stringify({ instances: { "fixture-Droid": { driver: "droidAgent", config: { cli } } } }));
  }
  const PATH = "/nonexistent";
  const nodeEnv = {
    ...verificationServerEnvironment({ OMB_VERIFY_LOOPBACK_ONLY: "1", OMB_DEV_TRUST_LOCAL_BROWSER: "0" }, nodeRoot, await freePortBlock([0, 1])),
    PATH,
  };
  await mkdir(nodeEnv.TMPDIR, { recursive: true });
  const node = await startupFrames(t, process.execPath, verificationServerArgs(nodeEnv, upstreamPath(".")), { cwd: upstreamPath("."), env: nodeEnv }, "", gates[0].release);
  const rust = await startupFrames(t, binary, [], {
    env: { OMB_DESKTOP_PARENT: "1", OMB_DATA_DIR: rustRoot, HOME: rustRoot, PATH },
  }, JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: randomBytes(32).toString("base64url") }) + "\n", gates[1].release);
  t.diagnostic(JSON.stringify({ node, rust }));
  assert.deepEqual(rust, node);
  assert.ok(node.after > 0, JSON.stringify({ node, rust }));
});
