// Runs the fake engine, and after the first user frame of a turn closes its own input the way a CLI that
// stopped reading would: a later write by the server meets a pipe with no reader. It ends the engine's input
// once the finish gate exists, so the engine exits after the turn as it does when its input closes.
import { spawn } from "node:child_process";
import { closeSync, existsSync } from "node:fs";
import { createInterface } from "node:readline";

const [command, ...args] = process.argv.slice(2);
const turn = args.includes("stream-json") && !args.includes("--no-session-persistence");
const child = spawn(command, args, { stdio: ["pipe", "inherit", "inherit"] });
child.stdin.on("error", () => {});
for (const signal of ["SIGTERM", "SIGINT"]) process.on(signal, () => child.kill(signal));
child.on("exit", (code, signal) => process.exit(code ?? (signal ? 1 : 0)));
process.stdin.on("error", () => {});
const lines = createInterface({ input: process.stdin });
let abandoned = false;
lines.on("close", () => {
  if (!abandoned) child.stdin.end();
});
lines.on("line", (line) => {
  child.stdin.write(line + "\n");
  if (!turn || !line.startsWith('{"type":"user"')) return;
  abandoned = true;
  lines.close();
  process.stdin.pause();
  closeSync(0);
  const gate = process.env.FAKE_CLAUDE_SLOW_FINISH_GATE;
  setInterval(() => {
    if (existsSync(gate)) child.stdin.end();
  }, 20);
});
