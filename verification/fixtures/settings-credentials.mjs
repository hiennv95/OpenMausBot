import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { pathToFileURL } from "node:url";

const directory = mkdtempSync(join(tmpdir(), "omb-credential-oracle-"));
try {
  process.env.OMB_DATA_DIR = directory;
  const source = process.env.OMB_VERIFY_UPSTREAM_SOURCE;
  const from = (file) => import(pathToFileURL(join(source, file)));
  const [{ loadConfig }, { keyStatus, nestedKeyStatus }, { liveSettingsFor }] = await Promise.all([
    from("server/config.ts"), from("server/key-hint.ts"), from("server/live-settings.ts"),
  ]);
  const providers = Object.fromEntries([
    "xai", "mistral", "minimax", "cerebras", "groq", "greenference", "modelgo", "meta",
    "deepseek", "treg", "postiz", "anthropic", "openai", "openrouter", "openaiCompat",
  ].map((name, index) => [name, { key: ` fixture-key-for-${String(index).padStart(4, "0")} ` }]));
  const stored = {
    ...providers,
    anthropic: { key: "elevenchars" },
    groq: { key: "\uFEFF\u00A0" },
    opencodeGo: { apiKey: "configured-opencode-demo" }, hindsight: { key: "fixture-hindsight-HIND" },
    composio: { apiKey: "fixture-composio-COMP" }, box: { token: "fixture-boat-token-BOAT" },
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
      OMB_ANTHROPIC_API_KEY: "fixture-from-env-NEW3", OMB_HINDSIGHT_API_KEY: "",
      COMPOSIO_API_KEY: "fixture-from-env-NEW4", BOX_TOKEN: "fixture-from-env-NEW5",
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
    ["OpenAI key is the default fallback",
      { openai: { key: "fixture-openai-key" }, live: { voice: "cedar", standby: true, readTypedReplies: false, historyMessages: 200, historyTotalChars: 60_000 } }, {}],
    ["Codex mode keeps the older saved Live key binding",
      { live: { provider: "custom", key: "fixture-live-key-LIVE", keyFor: "custom:gateway.example.invalid", customEndpoint: "https://gateway.example.invalid" } },
      { OMB_LIVE_PROVIDER: " Codex " }],
    ["saved Codex mode takes precedence over the saved provider",
      { live: { useCodex: true, provider: "gemini" }, tts: { geminiKey: "fixture-gemini-key" } }, {}],
    ["operator provider leaves Codex mode and normalizes endpoints and model",
      { live: { useCodex: true } },
      { OMB_LIVE_PROVIDER: "CUSTOM", OMB_CUSTOM_LIVE_ENDPOINT: " http://localhost:8844/v1 ", OMB_CUSTOM_LIVE_MODEL: " realm/model:v1 ", OMB_OPENAI_LIVE_KEY: "fixture-live-key" }],
    ["bound custom key with an unsafe HTTP endpoint",
      { live: { provider: "custom", customEndpoint: "http://gateway.example.invalid", key: "fixture-live-key", keyFor: "custom:gateway.example.invalid" } }, {}],
    ["bound custom key with endpoint credentials and a query",
      { live: { provider: "custom", customEndpoint: "https://user:test@gateway.example.invalid/v1?checked=1", key: "fixture-live-key", keyFor: "custom:gateway.example.invalid" } }, {}],
    ["Azure accepts its supported suffix and deployment",
      { live: { provider: "azure", azureEndpoint: " https://tenant.openai.azure.us/openai/v1 ", azureDeployment: " speech-production.2 ", key: "fixture-azure-key", keyFor: "azure:tenant.openai.azure.us" } }, {}],
    ["Azure uses its default deployment when the binding is complete",
      { live: { provider: "azure", azureEndpoint: "https://tenant.openai.azure.com", key: "fixture-azure-key", keyFor: "azure:tenant.openai.azure.com" } }, {}],
    ["saved custom endpoint permits supplementary Unicode within the character limit",
      { live: { provider: "custom", customEndpoint: "https://gateway.example.invalid/" + "🐭".repeat(140), key: "fixture-live-key", keyFor: "custom:gateway.example.invalid" } }, {}],
    ["saved custom endpoint exceeding the character limit is discarded",
      { live: { provider: "custom", customEndpoint: "https://gateway.example.invalid/" + "🐭".repeat(270), key: "fixture-live-key", keyFor: "custom:gateway.example.invalid" } }, {}],
    ["Azure rejects a DNS suffix lookalike",
      { live: { provider: "azure", azureEndpoint: "https://tenant.openai.azure.com.example.invalid", key: "fixture-azure-key", keyFor: "azure:tenant.openai.azure.com.example.invalid" } }, {}],
    ["Fish legacy key and provider history ceiling",
      { live: { provider: "fish", key: "legacy-fish-KEY1", keyFor: "fish", historyMessages: 200, historyMessageChars: 12_000, historyTotalChars: 60_000 } }, {}],
    ["Gemini preserves selected preferences",
      { live: { provider: "gemini", geminiModel: " models/gemini-live ", geminiVoice: " Puck ", freeTalk: true, historyTotalChars: 60_000 } },
      { OMB_GEMINI_API_KEY: "fixture-gemini-key" }],
    ["ElevenLabs reports a personal key while an agent is still unset",
      { live: { provider: "elevenlabs", standbyIdleSeconds: 20 }, tts: { key: "fixture-elevenlabs-key" } }, {}],
    ["included voice token cannot act as an ElevenLabs key",
      { live: { provider: "elevenlabs" }, tts: { key: "fixture-voice-relay-token" } },
      { OMB_CLOUD_VOICE_URL: "https://relay.example.invalid", OMB_CLOUD_VOICE_TOKEN: "fixture-voice-relay-token" }],
    ["a voice token without a relay URL has no included route",
      { live: { provider: "elevenlabs" }, tts: { key: "fixture-unpaired-voice-token" } },
      { OMB_CLOUD_VOICE_TOKEN: "fixture-unpaired-voice-token" }],
  ];
  const results = [];
  const fields = Object.fromEntries(Object.keys(providers).map((name) => [name, "key"]));
  Object.assign(fields, { opencodeGo: "apiKey", hindsight: "key", composio: "apiKey", box: "token" });
  for (const [name, config, env] of cases) {
    const file = join(directory, "config.json");
    writeFileSync(file, JSON.stringify(config), { mode: 0o600 });
    Object.assign(process.env, env);
    try {
      const loaded = loadConfig();
      const expected = Object.fromEntries(Object.entries(fields).map(([key, field]) => [key, keyStatus(loaded[key]?.[field])]));
      expected.savedKeys = nestedKeyStatus(loaded);
      results.push({ name, config, env, expected, live: liveSettingsFor(loaded) });
    } finally {
      for (const key of Object.keys(env)) delete process.env[key];
    }
  }
  process.stdout.write(JSON.stringify(results) + "\n");
} finally {
  rmSync(directory, { recursive: true, force: true });
}
