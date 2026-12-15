import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { pathToFileURL } from "node:url";

const directory = mkdtempSync(join(tmpdir(), "omb-credential-oracle-"));
try {
  process.env.OMB_DATA_DIR = directory;
  const source = process.env.OMB_VERIFY_UPSTREAM_SOURCE;
  const from = (file) => import(pathToFileURL(join(source, file)));
  const [{ loadConfig }, { keyStatus, nestedKeyStatus }] = await Promise.all([
    from("server/config.ts"), from("server/key-hint.ts"),
  ]);
  const providers = Object.fromEntries([
    "xai", "mistral", "minimax", "cerebras", "groq", "greenference", "modelgo", "meta",
    "deepseek", "treg", "postiz", "anthropic", "openai", "openrouter", "openaiCompat",
  ].map((name, index) => [name, { key: ` fixture-key-for-${String(index).padStart(4, "0")} ` }]));
  const stored = {
    ...providers,
    anthropic: { key: "elevenchars" },
    groq: { key: "\uFEFF\u00A0" },
    opencodeGo: { apiKey: "configured-opencode-demo" },
    tts: { key: "fixture-tts-TEST", geminiKey: "fixture-gemini-😺ab", cartesiaKey: "fixture-cartesia-TEST" },
    decider: { key: "fixture-jev-key-JEV0", openrouterKey: "fixture-or-key-OR20",
      workersAiToken: "fixture-workers-W500", customKey: "fixture-custom-DECI" },
    imageGen: { key: "fixture-openai-IM01", customApiKey: "fixture-custom-IM02", geminiKey: "fixture-gemini-IM03" },
  };
  const cases = [
    ["absent credentials", {}, {}],
    ["workspace credentials", stored, { ANTHROPIC_API_KEY: "fixture-ignored-stray" }],
    ["desktop environment and explicit empty override", stored, {
      OMB_OPENAI_API_KEY: "fixture-from-env-NEW1", OMB_MINIMAX_API_KEY: "",
      OMB_CUSTOM_IMAGE_KEY: "fixture-from-env-NEW2", OMB_CARTESIA_API_KEY: "",
      OMB_ANTHROPIC_API_KEY: "fixture-from-env-NEW3",
    }],
    ["legacy Fish Audio key", { live: { key: "legacy-fish-KEY1", keyFor: "fish" } }, {}],
    ["explicit Fish Audio key owns its slot",
      { live: { key: "legacy-fish-KEY1", keyFor: "fish" }, tts: { fishKey: "explicit-fish-KEY2" } }, {}],
    ["empty Fish Audio override still permits the legacy key",
      { live: { key: "legacy-fish-KEY1", keyFor: "fish" }, tts: { fishKey: "explicit-fish-KEY2" } },
      { OMB_FISH_AUDIO_API_KEY: "" }],
    ["saved key matches normalized endpoint",
      { live: { provider: "custom", customEndpoint: "https://EXAMPLE.invalid:443/v1", key: "fixture-live-LIVE", keyFor: "custom:example.invalid" } }, {}],
    ["saved key does not follow an endpoint change",
      { live: { provider: "azure", azureEndpoint: "https://different.invalid", key: "fixture-live-LIVE", keyFor: "azure:original.invalid" } }, {}],
    ["a differently cased saved destination is not adopted",
      { live: { provider: "custom", customEndpoint: "https://example.invalid/v1", key: "fixture-live-LIVE", keyFor: "CUSTOM:example.invalid" } }, {}],
    ["an explicitly empty saved destination is not a legacy OpenAI binding",
      { live: { provider: "openai", key: "fixture-live-LIVE", keyFor: "" } }, {}],
    ["operator pairs key and endpoint together", {}, {
      OMB_LIVE_PROVIDER: " CUSTOM ", OMB_CUSTOM_LIVE_ENDPOINT: "https://[::1]:8443/v1", OMB_OPENAI_LIVE_KEY: "fixture-from-env-LIVE",
    }],
    ["changed environment key loses the saved destination",
      { live: { key: "fixture-old-key-LIVE", provider: "azure", azureEndpoint: "https://example.invalid", keyFor: "azure:example.invalid" } },
      { OMB_OPENAI_LIVE_KEY: "fixture-from-env-LIVE" }],
  ];
  const results = [];
  const keys = [...Object.keys(providers), "opencodeGo"];
  for (const [name, config, env] of cases) {
    const file = join(directory, "config.json");
    writeFileSync(file, JSON.stringify(config), { mode: 0o600 });
    Object.assign(process.env, env);
    try {
      const loaded = loadConfig();
      const expected = Object.fromEntries(keys.map((key) => [
        key, keyStatus(loaded[key]?.[key === "opencodeGo" ? "apiKey" : "key"]),
      ]));
      expected.savedKeys = nestedKeyStatus(loaded);
      results.push({ name, config, env, expected });
    } finally {
      for (const key of Object.keys(env)) delete process.env[key];
    }
  }
  process.stdout.write(JSON.stringify(results) + "\n");
} finally {
  rmSync(directory, { recursive: true, force: true });
}
