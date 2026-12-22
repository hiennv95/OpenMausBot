import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { copyFile, mkdir, mkdtemp, readFile, writeFile } from "node:fs/promises";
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

/** How many startup `config` frames a server publishes before and after it announces its port. */
async function startupFrames(t, command, args, options, input) {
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
    for (const root of roots) {
      await writeFile(join(root, "environment-id"), environmentId);
      if (!installed) continue;
      const cli = join(root, "claude");
      const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
      await writeFile(cli, `#!/bin/sh\nexec ${quote(process.execPath)} ${quote(upstreamPath("server/testing/fake-claude-cli.ts"))} "$@"\n`, { mode: 0o700 });
      await writeFile(join(root, "config.json"), JSON.stringify({ instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } } }));
    }
    // Node's OpenCode read runs git before it looks for OpenCode, so git must not be found either.
    const PATH = "/nonexistent";
    const nodeEnv = {
      ...verificationServerEnvironment({ OMB_VERIFY_LOOPBACK_ONLY: "1", OMB_DEV_TRUST_LOCAL_BROWSER: "0" }, nodeRoot, await freePortBlock([0, 1])),
      PATH,
    };
    await mkdir(nodeEnv.TMPDIR, { recursive: true });
    const node = await startupFrames(t, process.execPath, verificationServerArgs(nodeEnv, upstreamPath(".")), { cwd: upstreamPath("."), env: nodeEnv }, "");
    const rust = await startupFrames(t, binary, [], {
      env: { OMB_DESKTOP_PARENT: "1", OMB_DATA_DIR: rustRoot, HOME: rustRoot, PATH, OMB_CLAUDE_DISPATCH: "1" },
    }, JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: randomBytes(32).toString("base64url") }) + "\n");
    t.diagnostic(JSON.stringify({ node, rust }));
    assert.equal(rust.after, node.after, JSON.stringify({ node, rust }));
    assert.ok(rust.before > 0, JSON.stringify({ node, rust }));
    t.after(() => Promise.all(roots.map(removeTempDir)));
  });
}
