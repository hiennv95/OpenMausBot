// Runs one scenario through pinned Node's Codex driver (codex-driver-node.mjs) and through the Rust driver
// (examples/codex_driver.rs) against the same fake app-server, and reads what the fake received.
import { execFile } from "node:child_process";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { upstreamPath } from "../../../../verification/upstream-source.mjs";

const run = promisify(execFile);
const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
export const rustDriver = join(dirname(binary), "examples", "codex_driver");
const nodeHarness = fileURLToPath(new URL("./codex-driver-node.mjs", import.meta.url));

export const fakeCli = () => {
  const path = upstreamPath("server/testing/fake-codex-app-server.ts");
  chmodSync(path, 0o755);
  return path;
};

const lines = (path) => (existsSync(path) ? readFileSync(path, "utf8").split("\n").filter(Boolean).map((line) => JSON.parse(line)) : []);

export const basePath = [dirname(process.execPath), "/usr/bin", "/bin"].join(":");

/** Variables a run may carry in from this process: nothing of the machine's own except what a scenario names. */
const baseEnvironment = (root) => ({
  PATH: basePath,
  HOME: join(root, "home"),
  CODEX_HOME: join(root, "home", ".codex"),
  OMB_DATA_DIR: join(root, "data"),
  OMB_APP_VERSION: "0.1.213",
  OMB_CODEX_SESSION_KEEP: "0",
  NODE_ENV: "production",
  ...(process.env.OMB_VERIFY_UPSTREAM_SOURCE ? { OMB_VERIFY_UPSTREAM_SOURCE: process.env.OMB_VERIFY_UPSTREAM_SOURCE } : {}),
});

/** `engine` is "node" or "rust"; `scenario.fake` is the fake's variables, `scenario.hostEnv` extra process variables. */
export async function play(engine, scenario) {
  const root = realpathSync(mkdtempSync(join(tmpdir(), `omb-codex-${engine}-`)));
  try {
    for (const dir of ["home/.codex", "data", "work"]) mkdirSync(join(root, dir), { recursive: true });
    for (const item of scenario.setup ?? []) {
      const path = join(root, item.path);
      mkdirSync(dirname(path), { recursive: true });
      if (item.target !== undefined) symlinkSync(item.target.replaceAll("<root>", root), path);
      else if (item.dir) mkdirSync(path, { recursive: true, mode: item.mode ?? 0o755 });
      else writeFileSync(path, item.content ?? "", { mode: item.mode ?? 0o644 });
      if (item.mode !== undefined && item.target === undefined) chmodSync(path, item.mode);
    }
    const dump = join(root, "dump.json");
    const calls = join(root, "calls.jsonl");
    const state = join(root, "state");
    const env = {
      ...baseEnvironment(root),
      FAKE_CODEX_DUMP: dump,
      FAKE_CODEX_CALL_LOG: calls,
      FAKE_CODEX_STATE: state,
      FAKE_CODEX_THREAD_IDS: "distinct",
      ...(scenario.gated ? { FAKE_CODEX_COMMAND_GATE: join(root, "gate") } : {}),
      ...Object.fromEntries(Object.entries(scenario.hostEnv ?? {}).map(([key, value]) => [key, value.replaceAll("<root>", root)])),
      ...Object.fromEntries(Object.entries(scenario.fake ?? {}).map(([key, value]) => [key, value.replaceAll("<root>", root)])),
    };
    const extras = engine === "node" ? scenario.nodeTurn : scenario.rustTurn;
    const input = { instanceId: "codex-test", fullAuto: false, gate: join(root, "gate"), ...scenario, cli: fakeCli(), turn: { cwd: join(root, "work"), ...scenario.turn, ...extras } };
    const file = join(root, "scenario.json");
    writeFileSync(file, JSON.stringify(input).replaceAll("<root>", root));
    const started = Date.now();
    const [command, args] = engine === "node" ? [process.execPath, [nodeHarness, file]] : [rustDriver, [file]];
    const { stdout } = await run(command, args, { env, maxBuffer: 64 * 1024 * 1024, timeout: 60_000 });
    const output = JSON.parse(stdout);
    const dumped = existsSync(dump) ? JSON.parse(readFileSync(dump, "utf8")) : null;
    return { ...output, dump: dumped, calls: lines(calls), root, ms: Date.now() - started };
  } catch (error) {
    error.root = root;
    throw error;
  }
}

export function cleanup(result) {
  rmSync(result.root, { recursive: true, force: true });
}
