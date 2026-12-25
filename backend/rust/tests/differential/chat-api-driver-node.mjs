// Plays one scenario through pinned Node's driver for that HTTP engine and prints what it emitted; the Rust twin is
// examples/chat_api_driver.rs. Run through verification/with-upstream.mjs.
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

const DRIVERS = {
  "openai-compat": "OpenAICompatDriver",
  grok: "GrokDriver",
  groq: "GroqDriver",
  cerebras: "CerebrasDriver",
  mistral: "MistralDriver",
  minimax: "MinimaxDriver",
  meta: "MetaDriver",
  modelgo: "ModelgoDriver",
  greenference: "GreenferenceDriver",
};

const scenario = JSON.parse(readFileSync(process.argv[2], "utf8"));
const module = pathToFileURL(join(process.env.OMB_VERIFY_UPSTREAM_SOURCE, `server/drivers/${scenario.engine}.ts`));
const driver = (await import(module))[DRIVERS[scenario.engine]];

const instance = await driver.create({
  instanceId: scenario.instanceId,
  displayName: undefined,
  environment: scenario.environment ?? {},
  enabled: true,
  config: driver.decodeConfig(scenario.config),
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
    // Answered after the listener returns, as a caller would.
    queueMicrotask(async () => {
      if (reaction.do === "interrupt") return void adapter.interruptTurn(scenario.turn.threadId);
      const outcome = await adapter.respondToRequest(scenario.turn.threadId, event.requestId, reaction.decision);
      responses.push({ requestId: event.requestId, outcome });
    });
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
