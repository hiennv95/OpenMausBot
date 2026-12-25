// Stands between the driver and the repository's fake Codex app-server (argv[2], then its arguments): before each
// turn/completed the fake sends, it sends one `error` notification for every message in FAKE_CODEX_ERRORS_BEFORE_COMPLETED.
// The fake has no way to say several errors, or an error after the person's Stop; both servers see the same sequence here.
import { spawn } from "node:child_process";

const [server, ...args] = process.argv.slice(2);
const errors = JSON.parse(process.env.FAKE_CODEX_ERRORS_BEFORE_COMPLETED ?? "[]");
const child = spawn(server, args, { stdio: ["pipe", "pipe", "inherit"], env: process.env });
process.stdin.pipe(child.stdin);
child.stdin.on("error", () => {});
for (const signal of ["SIGTERM", "SIGINT", "SIGHUP"]) process.on(signal, () => child.kill(signal));

let pending = "";
const forward = (line) => {
  let message;
  try { message = JSON.parse(line); } catch { process.stdout.write(`${line}\n`); return; }
  if (message.method === "turn/completed") {
    for (const text of errors) {
      process.stdout.write(`${JSON.stringify({ jsonrpc: "2.0", method: "error", params: { threadId: message.params?.threadId, turnId: message.params?.turn?.id, willRetry: false, error: { message: text, codexErrorInfo: null, additionalDetails: null } } })}\n`);
    }
  }
  process.stdout.write(`${line}\n`);
};
child.stdout.on("data", (chunk) => {
  pending += chunk;
  const lines = pending.split("\n");
  pending = lines.pop();
  for (const line of lines) if (line) forward(line);
});
child.on("exit", (code, signal) => {
  if (pending) forward(pending);
  process.exit(code ?? (signal ? 1 : 0));
});
