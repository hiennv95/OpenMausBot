import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { importUpstream } from "../upstream-source.mjs";

const { engineStatusFile, flushEngineStatusFiles } = await importUpstream("server/harness/engine-status-file.ts");
const { ENGINE_CLI_REASON_CODES } = await importUpstream("shared/engine-cli-reason.ts");
const root = process.argv[2];
const file = (name) => join(root, name, "providers", "engine-status.json");
const simple = (instanceId, snapshot) => ({ instanceId, driverKind: "codex", cli: null, snapshot });
const available = {
  state: "available", authenticated: true, chatgptPlan: false, freeFallback: false, unverified: true, busy: true,
  reason: "reviewed", authenticationUnavailableReason: "fixture", paidPlanRequired: "login", version: null,
  account: { email: "fixture@example.invalid", organization: "fixture", method: "login", ignored: "fixture marker" },
  update: { title: "update", message: "new version", command: "fixture update", serverInstall: false },
  warning: { title: "warning", message: "fixture warning", command: "omitted" },
  billing: "subscription", extra: "omitted",
};
const cases = {
  written: [
    { ...simple("desktop", available), cli: "/fixture/codex" },
    simple("no-cli", { state: "unavailable", authenticated: false, busy: true, unverified: true, version: "1.2.3", billing: "metered" }),
    { ...simple("cli-changed", available), cli: "/previous/codex" },
    { ...simple("driver-changed", available), driverKind: "claudeAgent" },
    simple("removed", available),
  ],
  historical: [
    null, 7,
    { instanceId: "no-cli", driverKind: "codex", snapshot: { state: "unavailable", account: [], update: { title: "partial" } } },
    simple("no-cli", { state: "unavailable", account: {}, reasonCode: { code: "unknown" }, version: 4, authenticated: "yes", billing: false }),
    simple("no-cli", { state: "invalid" }),
    { ...simple("bad-cli", available), cli: false },
    ...ENGINE_CLI_REASON_CODES.map((code, index) => simple(`reason-${index}`, {
      state: "unavailable",
      reasonCode: { code, params: { cli: "codex", engineName: "Codex", seconds: 1.5, kilobytes: 2, exitCode: "2", detail: "fixture", roots: "omitted" } },
    })),
  ],
  broken: null,
  missing: null,
};
const targets = {
  desktop: ["codex", "/fixture/codex"],
  "no-cli": ["codex", null],
  "driver-changed": ["codex", null],
  "cli-changed": ["codex", "/fixture/codex"],
  "bad-cli": ["codex", null],
  ...Object.fromEntries(ENGINE_CLI_REASON_CODES.map((_, index) => [`reason-${index}`, ["codex", null]])),
};
engineStatusFile(file("written")).save(cases.written);
flushEngineStatusFiles();
writeFileSync(file("historical"), JSON.stringify({ v: 1, engines: cases.historical }));
writeFileSync(file("broken"), "{incomplete");
const expected = Object.fromEntries(Object.keys(cases).map((name) => [
  name,
  Object.fromEntries(engineStatusFile(file(name)).read((id) => {
    if (!Object.hasOwn(targets, id)) return null;
    const [driverKind, cli] = targets[id];
    return { driverKind, cli };
  })),
]));
process.stdout.write(JSON.stringify({ targets, expected }) + "\n");
