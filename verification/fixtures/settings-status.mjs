import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { importUpstream, launchVerificationServer } from "../upstream-source.mjs";

const fields = [
  "budgets", "computerName", "language", "everyBotRules", "rooms", "mcp", "cacheKeepWarm", "onboarding",
  "profile", "signIn", "anthropic", "postiz", "openaiCompat", "live", "billing", "decisions", "localVm", "newBots",
  "automaticRecovery", "teammateSkills", "vps", "browserProfiles", "privacy", "opencodeGo", "tts",
];
const cases = [
  ["defaults", {}],
  ["stored values", {
    opencodeGo: { providerKeys: {
      ...Object.fromEntries(Array.from({ length: 21 }, (_, n) => [`Z${20 - n}_TOKEN`, "fixture-value"])),
      ANTHROPIC_API_KEY: "fixture-provider-secret",
      A_KEY: "x".repeat(4096),
      B_KEY: "x".repeat(4097),
      C_KEY: "has space",
      D_KEY: "has\tcontrol",
      E_KEY: "",
      F_KEY: 42,
      G_KEY: "étranger",
      [`H${"X".repeat(59)}_API_KEY`]: "fixture-value",
      [`I${"X".repeat(60)}_TOKEN`]: "fixture-value",
      COMPOSIO_API_KEY: "fixture-value",
      CURSOR_AUTH_TOKEN: "fixture-value",
      OMB_SECRET_TOKEN: "fixture-value",
      OPENCODE_API_KEY: "fixture-value",
      lower_API_KEY: "fixture-value",
      "1START_API_KEY": "fixture-value",
    } },
    browserProfiles: [
      { id: "Lab", name: " Legacy lab ", browser: "chrome", cdpUrl: " wss://127.0.0.1:9222/fixture-credential " },
      { id: "lab", name: "Owns lab partition" },
      { id: "Guest", name: "Mixed case guest" },
      { id: "twin", name: "Has another profile’s partition", partitionId: "Partition" },
      { id: "partition", name: "Uses a different partition", partitionId: "Other" },
      { id: "tab-2", name: "Fixed partition", partitionId: "tab-2" },
      { id: "TAB", name: "Reserved suffix skipped", partitionId: "tab-2", browser: "chrome", cdpUrl: "9222" },
      { id: "tab", name: "Preferred name" },
      { id: "unicode", name: "😺".repeat(40) },
    ],
    vps: { sshAlias: "primary-vps", cpus: 64, unused: "ignored" },
    vpsServers: [
      { name: " 🐭 Lab ", sshAlias: "lab", memoryGb: 128 },
      { name: "duplicate", sshAlias: "lab", cpus: 1 },
      { name: "wrong limit", sshAlias: "lab-2", cpus: 1.5 },
      { name: "Limit 60", sshAlias: "lab-2", cpus: 1 },
      { name: "contains\u200Dformat", sshAlias: "format" },
      { name: "😺".repeat(60), sshAlias: "unicode-limit" },
      { name: "😺".repeat(61), sshAlias: "too-long" },
      { name: "invalid alias", sshAlias: "-option" },
      { name: "strip extra", sshAlias: "lab-3", password: "fixture-key" },
      ...Array.from({ length: 25 }, (_, index) => ({ name: "Host", sshAlias: `host-${index}` })),
    ],
    threads: { maxConcurrentPerBot: 4, eventLogMaxBytes: 4 * 1024 ** 3, eventLogRetentionDays: 3650 },
    computerName: "\uFEFFDesk\u00a0",
    privacy: { offTheGrid: true, usageData: true, dailyCheckin: false },
    language: "vi",
    everyBotRules: "Keep original spacing. ",
    budgets: { monthlyUsd: 12.5, warnAtPercent: 92 },
    billing: { currency: "EUR", prices: {
      default: { inputPerMillion: 0, outputPerMillion: 1_000_000 },
      "driver/model": { inputPerMillion: 0.15, outputPerMillion: 0.875, cachedInputPerMillion: 0.014 },
    } },
    decisions: { retentionDays: 60 },
    localVm: { mode: "pool", maxInstances: 8, idleTimeoutMinutes: 5, preserveInstalledApps: true, memoryGb: 4, cpus: 2 },
    newBots: { effort: "ultra" },
    automaticRecovery: { enabled: true, backup: {
      instanceId: " \uFEFFstandalone", model: "alternate/model\u00a0", effort: "low", unused: "strip only this field",
    } },
    teammateSkills: " \uFEFFAsK ",
    rooms: { turnTimeoutMinutes: 1_440 },
    mcp: { callTimeoutMinutes: 1 },
    cacheKeepWarm: { enabled: true, windowMinutes: 15 },
    profile: { name: "Fixture person", email: "owner@example.invalid", aboutMe: "Private profile", avatarUrl: "/api/attachments/owner-avatar.webp" },
    signIn: { admins: ["Owner@example.invalid"], members: ["Reader@example.invalid"] },
    anthropic: { key: "fixture-anthropic-key-FIXT", everyClaudeBot: false },
    postiz: { key: "fixture-postiz-api-key-POST", url: "https://postiz.example.invalid" },
    openaiCompat: {
      url: "https://compatible.example.invalid/v1",
      key: "fixture-compatible-key-COMP",
      customHeaders: { enabled: false, headers: {
        "X-Zebra": "  public value  ", "X-API-Token": "fixture-token-MASK", "X-Alpha": "région",
      } },
    },
    live: {
      provider: "azure", azureEndpoint: " https://tenant.openai.azure.us/openai/v1 ",
      key: "fixture-pinned-live-key", keyFor: "azure:tenant.openai.azure.us", standby: true,
    },
    onboarding: {
      completedAt: " 2026-12-14T00:00:00Z ", version: 3, reelSeen: true,
      hintsSeen: [" first ", "\uFEFFsecond"], firstTurnAt: " 2026-12-15T00:00:00Z ",
    },
  }],
  ["recoverable invalid values", {
    threads: { maxConcurrentPerBot: 16, eventLogMaxBytes: 4 * 1024 ** 3 + 1, eventLogRetentionDays: 0 },
    browserProfiles: [
      { id: "valid", name: "Valid", accent: "blue" },
      { id: "invalid-optionals", name: "Valid name", browser: "bad", partitionId: "%invalid" },
      { id: "invalid", name: "CDP must be Chrome", cdpUrl: "9222" },
    ],
    vps: { sshAlias: "valid-but-invalid-limits", cpus: 65 },
    vpsServers: { unexpected: true },
    computerName: "😺".repeat(32),
    language: 7,
    everyBotRules: "a".repeat(24_001),
    budgets: { monthlyUsd: 0, warnAtPercent: 2.5 },
    billing: { currency: "eur", prices: {
      "": { inputPerMillion: 1, outputPerMillion: 2 },
      ["__proto__"]: { inputPerMillion: 1, outputPerMillion: 2 },
      ["🐭".repeat(160)]: { inputPerMillion: 1.25, outputPerMillion: 0, cachedInputPerMillion: -1 },
      ["x".repeat(161)]: { inputPerMillion: 3, outputPerMillion: 4 },
      missingInput: { outputPerMillion: 0, unrelated: "ignored" },
      invalidOutput: { inputPerMillion: 3, outputPerMillion: 1_000_001 },
    } },
    decisions: { retentionDays: 3_651 },
    localVm: { mode: "external", maxInstances: 0, idleTimeoutMinutes: 1_441, preserveInstalledApps: "true" },
    newBots: { effort: "MAX" },
    automaticRecovery: { enabled: true, backup: { instanceId: "engine", model: "alternate", effort: "low", variant: "fast" } },
    teammateSkills: "unknown",
    rooms: { turnTimeoutMinutes: 1_441 },
    mcp: { callTimeoutMinutes: 61, unrelated: true },
    cacheKeepWarm: { enabled: "yes", windowMinutes: 20 },
    profile: { name: 5, email: false, aboutMe: "kept", avatarUrl: "https://tracker.example.invalid/pixel.png" },
    signIn: { admins: ["valid@example.invalid", 0], members: ["m".repeat(321), "valid-member@example.invalid"] },
    anthropic: { everyClaudeBot: "false" },
    postiz: { url: false },
    openaiCompat: { key: "fixture-compatible-key-COMP", customHeaders: {
      enabled: true, headers: [{ name: "host", value: "protected.example.invalid" }],
    } },
    live: { provider: "custom", customEndpoint: "http://remote.example.invalid", voice: "Invalid", idleMinutes: 61 },
    onboarding: { completedAt: 7, version: 1001, reelSeen: false, hintsSeen: ["valid", "", 7, " 😺 "], firstTurnAt: " " },
  }],
  ["profile character count, underscore avatar, and oversized sign-in list", {
    profile: { aboutMe: "😺".repeat(12_001), avatarUrl: "/api/attachments/owner_avatar.png" },
    signIn: { admins: Array.from({ length: 501 }, () => "owner@example.invalid") },
    automaticRecovery: { enabled: true, backup: { instanceId: "🐭".repeat(101), model: "alternate" } },
  }],
  ["unrecognized avatar extension", {
    profile: { avatarUrl: "/api/attachments/owner-avatar.jpeg" },
    openaiCompat: { customHeaders: { enabled: false } },
    decisions: { retentionDays: 60 }, localVm: { mode: "per-bot", maxInstances: 1, idleTimeoutMinutes: 1_440 },
    newBots: { effort: "none" },
    automaticRecovery: { enabled: false, backup: { instanceId: "engine", model: "alternate", variant: "fast::custom" } },
    teammateSkills: " OFF ",
  }],
];

cases.push(["minimum thread settings", {
  threads: { maxConcurrentPerBot: 1, eventLogMaxBytes: 256 * 1024, eventLogRetentionDays: 1 },
}]);
cases.push(["invalid required thread setting", {
  threads: { maxConcurrentPerBot: "4", eventLogMaxBytes: 256 * 1024, eventLogRetentionDays: 7 },
}]);

for (const [index, automaticRecovery] of [
  { enabled: true },
  { enabled: true, backup: { instanceId: "engine", model: "alternate", effort: null } },
  { enabled: true, backup: { instanceId: "engine", model: "alternate", variant: "fast\u0085" } },
  { enabled: true, backup: { instanceId: "engine", model: "alternate", variant: " 😺" } },
  { enabled: true, backup: { instanceId: "engine", model: "alternate", variant: "😺".repeat(129) } },
  { enabled: true, backup: { instanceId: "🐭".repeat(200), model: "😺".repeat(500), variant: "😺".repeat(128) } },
  { enabled: true, backup: { instanceId: "🐭".repeat(201), model: "alternate" } },
  { enabled: true, backup: { instanceId: "engine", model: "😺".repeat(501) } },
  { enabled: true, ignored: false, backup: { instanceId: "engine", model: "alternate" } },
  { enabled: false, backup: { instanceId: "engine", model: "alternate", variant: "" } },
].entries()) {
  cases.push([`recovery validation case ${index + 1}`, { automaticRecovery }]);
}

for (const [provider, voice] of [
  ["elevenlabs", "configured-voice"], ["fish", "fish-voice"], ["system", "Alex"], ["chatterbox", "custom-voice"],
  ["xai", "Leo"], ["gemini", "Kore"], ["openai", "marin"], ["deepseek", "stella"], ["cartesia", "cartesia-voice"],
  ["gemini", "not-a-gemini-voice"], ["deepseek", "not-a-deepseek-voice"],
]) {
  cases.push([`voice status ${provider}/${voice}`, {
    tts: {
      provider, voice, key: "fixture-elevenlabs-key", fishKey: "fixture-fish-key",
      cartesiaKey: "fixture-cartesia-key", baseUrl: " https://speech.example.invalid ", model: provider === "gemini" ? "" : "local-model",
      everyReply: true, playbackRate: 1.5, callPauseMs: 2500, hearWith: "elevenlabs", hearLanguage: " Vi ",
      fishModel: "drama-3", fishSynthesis: { temperature: 0.4, topP: 0, speed: 1.25, mp3Bitrate: 128, secret: "private" },
    },
    imageGen: { geminiKey: "fixture-gemini-key" }, openai: { key: "fixture-openai-key" },
    xai: { key: "fixture-xai-key" }, deepseek: { key: "fixture-deepseek-key" },
  }]);
}

async function readStatus([name, config]) {
  const owner = randomBytes(32).toString("base64url");
  const server = await launchVerificationServer({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner,
    OMB_DEV_TRUST_LOCAL_BROWSER: "0",
  }, undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (stored) => {
    Object.assign(stored, config);
  });
  try {
    const response = await fetch(server.info.url + "/api/config", {
      headers: { origin: server.info.url, "x-openmausbot-desktop-owner": owner },
      signal: AbortSignal.timeout(5_000),
    });
    assert.equal(response.status, 200);
    const status = await response.json();
    const validLimit = Number.isInteger(config.threads?.maxConcurrentPerBot);
    const expected = Object.fromEntries([...fields, ...(validLimit ? ["threads"] : [])].map((key) => {
      assert.ok(Object.hasOwn(status, key), key);
      return [key, status[key]];
    }));
    return { name, config: JSON.stringify(config), expected, defaultThreads: status.threads };
  } finally {
    await server.close();
  }
}
const results = [];
for (let index = 0; index < cases.length; index += 4) {
  for (const result of await Promise.allSettled(cases.slice(index, index + 4).map(readStatus))) {
    if (result.status === "rejected") throw result.reason;
    results.push(result.value);
  }
}
const { signInFromEnv } = await importUpstream("server/sign-in-env.ts");
const { decisionRetentionDays } = await importUpstream("server/decision-log.ts");
const { privacyStatus } = await importUpstream("shared/privacy.ts");
const privacyCases = [
  [{}, {}],
  [{ usageData: false, dailyCheckin: true }, { OMB_OFF_THE_GRID: "\uFEFFYeS\u00a0" }],
  [{ usageData: true, dailyCheckin: true }, { OMB_TELEMETRY: " OFF ", DO_NOT_TRACK: "1", OMB_DAILY_CHECKIN: "no" }],
  [{ usageData: false, dailyCheckin: false }, { DO_NOT_TRACK: "on" }],
  [{ usageData: true, dailyCheckin: true }, { DO_NOT_TRACK: " false ", OMB_TELEMETRY: "1", OMB_DAILY_CHECKIN: "true" }],
].map(([privacy, env]) => ({ config: JSON.stringify({ privacy }), env, expected: privacyStatus(privacy, env) }));
const decisionCases = ["", "1e3", "+4", "0o10", "0b1010", "\uFEFF0x20\u00a0", "3650", "3651", "2.5", "-0", "12 days", "\u00857"]
  .map((value) => {
    const env = { OMB_DECISION_RETENTION_DAYS: value };
    return { env, expected: decisionRetentionDays(42, env) };
  });
const signInCases = [
  { OMB_SIGNIN_EMAILS: " OWNER@example.invalid,\uFEFF SECOND@example.invalid", OMB_SIGNIN_MEMBER_EMAILS: " , \u00a0" },
  { OMB_SIGNIN_MEMBER_EMAILS: "FIRST@example.invalid, FIRST@example.invalid \u0085SECOND@example.invalid" },
].map((env) => {
  const config = { signIn: { admins: ["saved-owner@example.invalid"], members: ["saved-member@example.invalid"] } };
  return { config: JSON.stringify(config), env, expected: { ...config.signIn, ...signInFromEnv(env) } };
});
const { summarizeCustomHeaders } = await importUpstream("server/drivers/openai-compat-headers.ts");
const array = (...headers) => ({ enabled: true, headers });
const headerCases = [
  ["name, flag, credential shape, JWT, private key marker and optional public template", array(
    { name: "X-API-Token", value: "fixture-auth-X19" },
    { name: "X-Private", value: "{threadId}", secret: true },
    { name: "X-Region", value: "sk-proj-synthetic-api-key-123456789" },
    { name: "X-Location", value: "eyJabcdefgh.abcdefgh.abcdefgh" },
    { name: "X-Hint", value: "-----BEGIN PRIVATE KEY-----" },
    { name: "X-Overlap", value: `SG.${"A".repeat(22)}.ghp_${"A".repeat(39)}-` },
    { name: "X-Public", value: " {providerInstanceId}/{botId}/{turnId} ", required: false },
  )],
  ["legacy key order", { enabled: false, headers: {
    "X-Zed": "public", "4294967295": "normal string key", "4294967294": "last index",
    "3": "third", "1": "first", "X-First": "other",
  } }],
  ["duplicate case-insensitive name", array({ name: "x-name", value: "a" }, { name: "X-Name", value: "b" })],
  ["unknown variable", array({ name: "X-Route", value: "{unknown}" })],
  ["control code", array({ name: "X-Route", value: "a\r\nb" })],
  ["non-byte character", array({ name: "X-Route", value: "\u0100" })],
  ["null headers", { enabled: true, headers: null }],
  ["null flag", array({ name: "X-Route", value: "value", secret: null })],
  ["protected name", array({ name: " AUTHORIZATION ", value: "would-not-be-used" })],
  ["invalid name", array({ name: ":path", value: "would-not-be-used" })],
  ["limits", array(...Array.from({ length: 33 }, (_, index) => ({ name: `X-${index}`, value: "public" })))],
  ["invalid short secret", array({ name: "X-Key", value: "short" })],
  ["too many value bytes", array({ name: "X-Public", value: "v".repeat(2049) })],
  ["literal redaction marker without a secret rule", array({ name: "X-Public", value: "[REDACTED]" })],
].map(([name, customHeaders]) => ({
  name, config: JSON.stringify({ openaiCompat: { customHeaders } }),
  expected: summarizeCustomHeaders(customHeaders) ?? null,
}));
const { gateHost } = await importUpstream("server/process-room.ts");
const threadGateCases = ["", "0", "invalid", " OFF ", "auto", " Auto ", "4", "00"].map((setting) => ({
  setting,
  ungated: gateHost({ OMB_TURNS_MAX_RUNNING: setting }, "darwin") === null,
}));
const { defaultBotThreads } = await importUpstream("server/bot-thread-limits.ts");
const { boxMemory } = await importUpstream("server/box-memory.ts");
const linuxThreads = {
  defaultThreads: defaultBotThreads({ memoryGate: false, totalBytes: boxMemory().bytes }),
  gateCases: [
    {},
    ...["", "0", "invalid", " OFF ", "auto", " Auto ", "4", "00"].map((setting) => ({ OMB_TURNS_MAX_RUNNING: setting })),
    { OMB_CLOUD_ROLE: "home" },
    { OMB_CLOUD_ROLE: "team", OMB_DESKTOP_PARENT: "1" },
    { OMB_CLOUD_ROLE: " home" },
    { OMB_DESKTOP_PARENT: "1", OMB_TURNS_MAX_RUNNING: "auto" },
  ].map((env) => ({ env, ungated: gateHost(env, "linux") === null })),
};
process.stdout.write(JSON.stringify({ results, signInCases, headerCases, decisionCases, privacyCases, threadGateCases, linuxThreads }) + "\n");
