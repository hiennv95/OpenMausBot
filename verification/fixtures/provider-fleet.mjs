import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { importUpstream } from "../upstream-source.mjs";

const directory = mkdtempSync(join(tmpdir(), "omb-node-provider-fleet-"));
process.env.OMB_DATA_DIR = directory;
process.env.HOME = directory;
try {
  const { instanceConfigs, loadConfig } = await importUpstream("server/config.ts");
  const { BUILT_IN_DRIVERS } = await importUpstream("server/drivers/builtIn.ts");
  const cases = [
    ["missing fleet", "{}"],
    ["empty fleet", '{"instances":{}}'],
    ["explicit isolated fleet", '{"instances":{"desk":{"driver":"codex","access":"custom"},"local":{"driver":"openai-compat","displayName":"Laptop"}}}'],
    ["product additions respect configuration", JSON.stringify({ instances: {
      codex: { driver: "codex", enabled: false, hidden: true, environment: { CODEX_HOME: "/fixture/account" } },
      claude: { driver: "claudeAgent", displayName: "Work" },
      githubCopilot: { driver: "copilotAgent", enabled: false, displayName: "" },
      chatgpt: { driver: "codex", displayName: "Personal plan" },
      openai: { driver: "openai-compat", access: "custom" },
      openrouter: { driver: "acp-fork" },
    } })],
    ["retired Computer entry", '{"instances":{"computer":{"driver":"boxAgent"}}}'],
    ["reuse of Computer id", '{"instances":{"computer":{"driver":"qwenAgent"}}}'],
    ["removed product entry still triggers additions", '{"instances":{"codex":{"driver":"boxAgent"}}}'],
    ["recoverable settings errors", '{"instances":{"invalid":{"driver":3},"valid":{"driver":"codex","displayName":2,"hidden":"yes","enabled":0,"access":"other"},"unknown":{"driver":"custom-fork","hidden":true}}}'],
    ["object order and duplicate keys", '{"instances":{"a":{"driver":"piAgent"},"10":{"driver":"qwenAgent"},"2":{"driver":"clineAgent"},"4294967295":{"driver":"qwenAgent"},"4294967294":{"driver":"droidAgent"},"a":{"driver":"codex","enabled":false},"__proto__":{"driver":"codex"}}}'],
    ["API aliases follow only the matching driver", '{"instances":{"xaiApi":{"driver":"grok"},"claudeApi":{"driver":"claudeAgent"},"openai":{"driver":"codex"},"openrouter":{"driver":"openai-compat"}}}'],
    ["wrong fleet type recovers identity defaults", '{"instances":[]}'],
    ["explicit null fleet recovers identity defaults", '{"instances":null}'],
    ["all rejected rows recover identity defaults", '{"instances":{"invalid":{"driver":false}}}'],
  ];
  const results = cases.map(([name, config]) => {
    writeFileSync(join(directory, "config.json"), config);
    const expected = Object.entries(instanceConfigs(loadConfig())).map(([id, row]) => ({
      id,
      driver: row.driver,
      displayName: row.displayName ?? BUILT_IN_DRIVERS.find((driver) => driver.driverKind === row.driver)?.metadata.displayName ?? id,
      access: row.access ?? null,
      enabled: row.enabled !== false,
      hidden: row.hidden === true,
    }));
    return { name, config, expected };
  });
  process.stdout.write(JSON.stringify(results) + "\n");
} finally {
  rmSync(directory, { recursive: true, force: true });
}
