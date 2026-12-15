import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { launchVerificationServer } from "../upstream-source.mjs";

const fields = [
  "budgets", "computerName", "language", "everyBotRules", "rooms", "mcp", "cacheKeepWarm", "onboarding",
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
    onboarding: { completedAt: 7, version: 1001, reelSeen: false, hintsSeen: ["valid", "", 7, " 😺 "], firstTurnAt: " " },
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
process.stdout.write(JSON.stringify(results) + "\n");
