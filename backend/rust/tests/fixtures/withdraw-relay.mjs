import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { createInterface } from "node:readline";

// Withdraws a tool request, as Claude Code does with `control_cancel_request`, once a file named after it appears.
const [engine, gates, ...args] = process.argv.slice(2);
const child = spawn(engine, args, { stdio: ["inherit", "pipe", "inherit"] });
const open = new Map();
createInterface({ input: child.stdout }).on("line", (line) => {
  process.stdout.write(line + "\n");
  let frame;
  try { frame = JSON.parse(line); } catch { return; }
  if (frame.type === "control_request" && frame.request.tool_use_id) open.set(frame.request.tool_use_id, frame.request_id);
});
const poll = setInterval(() => {
  for (const [tool, request] of open) {
    if (!existsSync(`${gates}/${tool}`)) continue;
    open.delete(tool);
    process.stdout.write(JSON.stringify({ type: "control_cancel_request", request_id: request }) + "\n");
  }
}, 20);
for (const signal of ["SIGTERM", "SIGINT"]) process.on(signal, () => child.kill(signal));
child.on("close", (code) => { clearInterval(poll); process.exitCode = code ?? 1; });
