import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { importUpstream, launchVerificationServer } from "../upstream-source.mjs";

const fields = [
  "budgets", "computerName", "language", "everyBotRules", "rooms", "mcp", "cacheKeepWarm", "onboarding",
  "profile", "signIn", "anthropic", "postiz",
];
const cases = [
  ["defaults", {}],
  ["stored values", {
    computerName: "\uFEFFDesk\u00a0",
    language: "vi",
    everyBotRules: "Keep original spacing. ",
    budgets: { monthlyUsd: 12.5, warnAtPercent: 92 },
    rooms: { turnTimeoutMinutes: 1_440 },
    mcp: { callTimeoutMinutes: 1 },
    cacheKeepWarm: { enabled: true, windowMinutes: 15 },
    profile: { name: "Fixture person", email: "owner@example.invalid", aboutMe: "Private profile", avatarUrl: "/api/attachments/owner-avatar.webp" },
    signIn: { admins: ["Owner@example.invalid"], members: ["Reader@example.invalid"] },
    anthropic: { key: "fixture-anthropic-key-FIXT", everyClaudeBot: false },
    postiz: { key: "fixture-postiz-api-key-POST", url: "https://postiz.example.invalid" },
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
    rooms: { turnTimeoutMinutes: 1_441 },
    mcp: { callTimeoutMinutes: 61, unrelated: true },
    cacheKeepWarm: { enabled: "yes", windowMinutes: 20 },
    profile: { name: 5, email: false, aboutMe: "kept", avatarUrl: "https://tracker.example.invalid/pixel.png" },
    signIn: { admins: ["valid@example.invalid", 0], members: ["m".repeat(321), "valid-member@example.invalid"] },
    anthropic: { everyClaudeBot: "false" },
    postiz: { url: false },
    onboarding: { completedAt: 7, version: 1001, reelSeen: false, hintsSeen: ["valid", "", 7, " 😺 "], firstTurnAt: " " },
  }],
  ["profile character count, underscore avatar, and oversized sign-in list", {
    profile: { aboutMe: "😺".repeat(12_001), avatarUrl: "/api/attachments/owner_avatar.png" },
    signIn: { admins: Array.from({ length: 501 }, () => "owner@example.invalid") },
  }],
  ["unrecognized avatar extension", {
    profile: { avatarUrl: "/api/attachments/owner-avatar.jpeg" },
  }],
];

const results = [];
for (const [name, config] of cases) {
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
    results.push({ name, config, expected });
  } finally {
    await server.close();
  }
}
const { signInFromEnv } = await importUpstream("server/sign-in-env.ts");
const signInCases = [
  { OMB_SIGNIN_EMAILS: " OWNER@example.invalid,\uFEFF SECOND@example.invalid", OMB_SIGNIN_MEMBER_EMAILS: " , \u00a0" },
  { OMB_SIGNIN_MEMBER_EMAILS: "FIRST@example.invalid, FIRST@example.invalid \u0085SECOND@example.invalid" },
].map((env) => {
  const config = { signIn: { admins: ["saved-owner@example.invalid"], members: ["saved-member@example.invalid"] } };
  return { config, env, expected: { ...config.signIn, ...signInFromEnv(env) } };
});
process.stdout.write(JSON.stringify({ results, signInCases }) + "\n");
