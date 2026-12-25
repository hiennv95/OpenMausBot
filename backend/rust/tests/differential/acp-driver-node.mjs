// Plays one scenario through pinned Node's driver for that engine and prints what it emitted; the Rust twin is
// examples/acp_driver.rs. Run through verification/with-upstream.mjs, with the fake agent's variables in the environment.
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

const DRIVERS = {
  clineAgent: ["cline", "ClineAgentDriver"],
  commandCodeAgent: ["command-code", "CommandCodeAgentDriver"],
  copilotAgent: ["copilot", "CopilotAgentDriver"],
  customAcp: ["custom", "CustomAcpDriver"],
  devinAgent: ["devin", "DevinAgentDriver"],
  droidAgent: ["droid", "DroidAgentDriver"],
  geminiAgent: ["gemini", "GeminiAgentDriver"],
  grokAgent: ["grok", "GrokAgentDriver"],
  hermesAgent: ["hermes", "HermesAgentDriver"],
  kimiAgent: ["kimi", "KimiAgentDriver"],
  kiroAgent: ["kiro", "KiroAgentDriver"],
  minimaxCodeAgent: ["minimax-code", "MinimaxCodeAgentDriver"],
  mistralVibeAgent: ["mistral-vibe", "MistralVibeAgentDriver"],
  ompAgent: ["omp", "OmpAgentDriver"],
  opencodeGo: ["opencode-go", "OpenCodeGoDriver"],
  pi: ["../pi", "PiDriver"],
  qoderAgent: ["qoder", "QoderAgentDriver"],
  qwenAgent: ["qwen", "QwenAgentDriver"],
};

const scenario = JSON.parse(readFileSync(process.argv[2], "utf8"));
const [module, name] = DRIVERS[scenario.engine];
const driver = (await import(pathToFileURL(join(process.env.OMB_VERIFY_UPSTREAM_SOURCE, `server/drivers/acp/${module}.ts`))))[name];

const instance = await driver.create({
  instanceId: scenario.instanceId,
  displayName: undefined,
  environment: scenario.environment ?? {},
  enabled: true,
  config: driver.decodeConfig({ cli: scenario.cli }),
});
const { adapter } = instance;
const events = [];
const responses = [];
const reactions = [...(scenario.reactions ?? [])];
let finished;
const completed = new Promise((resolve) => { finished = resolve; });
adapter.onEvent((event) => {
  events.push(event);
  const index = reactions.findIndex((reaction) => Object.entries(reaction.when).every(([key, value]) => event[key] === value));
  if (index >= 0) {
    const [reaction] = reactions.splice(index, 1);
    if (reaction.do === "respond") {
      adapter.respondToRequest(scenario.turn.threadId, event.requestId, reaction.decision).then((outcome) => responses.push({ requestId: event.requestId, outcome }));
    } else void adapter.interruptTurn(scenario.turn.threadId);
  }
  if (event.type === "turn.completed") finished();
});

let sent;
try {
  sent = await adapter.sendTurn(scenario.turn);
} catch (error) {
  process.stdout.write(JSON.stringify({ error: error instanceof Error ? error.message : String(error) }));
  process.exit(0);
}
const hold = setInterval(() => {}, 1 << 30);
await completed;
clearInterval(hold);
await adapter.stopAll();
await instance.dispose();
process.stdout.write(JSON.stringify({ turnId: sent.turnId, events, responses }));
process.exit(0);
