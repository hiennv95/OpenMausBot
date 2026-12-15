import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { importUpstream, launchVerificationServer } from "../upstream-source.mjs";

const fields = [
  "budgets", "computerName", "language", "everyBotRules", "rooms", "mcp", "cacheKeepWarm", "onboarding",
  "profile", "signIn", "anthropic", "postiz", "openaiCompat", "live", "billing", "decisions", "localVm", "newBots",
  "automaticRecovery", "teammateSkills",
];
const cases = [
  ["defaults", {}],
  ["stored values", {
    computerName: "\uFEFFDesk\u00a0",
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
    const expected = Object.fromEntries(fields.map((key) => {
      assert.ok(Object.hasOwn(status, key), key);
      return [key, status[key]];
    }));
    return { name, config: JSON.stringify(config), expected };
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
process.stdout.write(JSON.stringify({ results, signInCases, headerCases, decisionCases }) + "\n");
