// Plays one scenario through pinned Node's Codex driver and prints what it emitted; codex-driver-rust.mjs's twin
// is examples/codex_driver.rs. Run through verification/with-upstream.mjs, with the fake app-server's variables in the environment.
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

const scenario = JSON.parse(readFileSync(process.argv[2], "utf8"));
const source = process.env.OMB_VERIFY_UPSTREAM_SOURCE;
const { CodexDriver } = await import(pathToFileURL(join(source, "server/drivers/codex.ts")));

const instance = await CodexDriver.create({
  instanceId: scenario.instanceId,
  displayName: "Codex Test",
  environment: scenario.environment ?? {},
  enabled: true,
  config: { cli: scenario.cli, fullAuto: scenario.fullAuto === true },
});
const { adapter } = instance;
const events = [];
const responses = [];
const reactions = (scenario.reactions ?? []).map((reaction) => ({ ...reaction, done: false }));
const matches = (event, when) => Object.entries(when).every(([key, value]) => event[key] === value);
let finished;
const completed = new Promise((resolve) => { finished = resolve; });
adapter.onEvent((event) => {
  events.push(event);
  for (const reaction of reactions) {
    if (reaction.done || !matches(event, reaction.when)) continue;
    reaction.done = true;
    if (reaction.do === "respond") {
      adapter.respondToRequest(scenario.turn.threadId, event.requestId, reaction.decision).then((outcome) => responses.push({ requestId: event.requestId, outcome }));
    } else if (reaction.do === "interrupt") {
      void adapter.interruptTurn(scenario.turn.threadId);
    } else if (reaction.do === "steer") {
      adapter.steer(scenario.turn.threadId, reaction.text).then((outcome) => {
        responses.push({ steer: outcome });
        if (reaction.release) writeFileSync(scenario.gate, "");
      });
    }
  }
  if (event.type === "turn.completed") finished();
});

let sent;
try {
  sent = await adapter.sendTurn({ ...scenario.turn, ...(scenario.turn.noEngineImages ? { noEngineImages: true } : {}) });
} catch (error) {
  process.stdout.write(JSON.stringify({ error: error instanceof Error ? error.message : String(error) }));
  process.exit(0);
}
// The server's own sockets keep its event loop alive; the retry timer here is unref'd, so hold it open.
const hold = setInterval(() => {}, 1 << 30);
await completed;
clearInterval(hold);
const pid = adapter.enginePid?.(scenario.turn.threadId);
await adapter.stopAll();
await instance.dispose();
process.stdout.write(JSON.stringify({ turnId: sent.turnId, events, responses, pid: pid ?? null }));
process.exit(0);
