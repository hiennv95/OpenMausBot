// Places for the Codex chat tests: pinned Node or the Rust binary over a seeded workspace, each with the repository's fake
// Codex app-server as the bot's engine, an isolated HOME and data folder, and a feed of the person's frames.
import assert from "node:assert/strict";
import { chmodSync } from "node:fs";
import { mkdir, mkdtemp, readFile, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { randomBytes, randomUUID } from "node:crypto";
import { DatabaseSync } from "node:sqlite";
import { copyVerificationWorkspace, launchVerificationServer, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { openSse } from "../../../../server/testing/sse.ts";
import { copyFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { ownerHeader, request, seedFixture, startRust, waitFor } from "./handoff-run-rig.mjs";

const errorsProxy = fileURLToPath(new URL("./codex-fake-errors.mjs", import.meta.url));

export { request, waitFor };
const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
export const MODEL = "gpt-fake-default";

/** `fake` is the fake app-server's variables; values may hold `<root>`. */
async function fakeCodex(root, fake) {
  const cli = join(root, "codex-fake");
  const server = upstreamPath("server/testing/fake-codex-app-server.ts");
  chmodSync(server, 0o755);
  await writeFile(cli, [
    "#!/bin/sh",
    `export FAKE_CODEX_DUMP=${quote(join(root, "dump.json"))} FAKE_CODEX_CALL_LOG=${quote(join(root, "calls.jsonl"))} FAKE_CODEX_STATE=${quote(join(root, "state"))}`,
    "export FAKE_CODEX_THREAD_IDS=distinct",
    ...Object.entries(fake).map(([key, value]) => `export ${key}=${quote(String(value).replaceAll("<root>", root))}`),
    fake.FAKE_CODEX_ERRORS_BEFORE_COMPLETED ? `exec ${quote(process.execPath)} ${quote(errorsProxy)} ${quote(server)} "$@"` : `exec ${quote(server)} "$@"`, "",
  ].join("\n"), { mode: 0o700 });
  return cli;
}

/** The repository's fake Claude CLI, keeping every prompt it is given. */
async function fakeClaude(root) {
  const cli = join(root, "claude-fake");
  const executable = [process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(quote).join(" ");
  await writeFile(cli, [
    "#!/bin/sh",
    "export FAKE_CLAUDE_VERSION=2.1.284 FAKE_CLAUDE_TOOL_CALLS='[]'",
    `export FAKE_CLAUDE_PROMPTS=${quote(join(root, "prompts.jsonl"))}`,
    `exec ${executable} "$@"`, "",
  ].join("\n"), { mode: 0o700 });
  return { driver: "claudeAgent", config: { cli, tools: [] } };
}

/** A Node or Rust place with one Codex bot `chat` (and the starter). `level` is the bot's approval level. */
/** A zone with one name for Node's ICU and for Rust's tz database, so a limit's reset time reads alike on both. */
const ZONE = "Europe/Berlin";

export async function startCodexPlace(kind, format, { fake = {}, level = "ask", names = ["chat"], patches = {}, config = {}, prepare, env = {}, claude = false } = {}) {
  const root = await mkdtemp(join(tmpdir(), "openmausbot-codex-chat-"));
  const owner = randomBytes(32).toString("base64url");
  const selection = claude ? { instanceId: "claude", model: "claude-sonnet-5" } : { instanceId: "codex", model: MODEL };
  const seeded = await seedFixture(root, format, names, Object.fromEntries(names.map((name) => [name, { modelSelection: selection, approvalMode: level, autoApprove: false, ...patches[name] }])));
  await writeFile(join(root, "environment-id"), randomUUID());
  await mkdir(join(root, "home", ".codex"), { recursive: true });
  const cli = await fakeCodex(root, fake);
  const instances = { codex: { driver: "codex", config: { cli } }, ...(claude ? { claude: await fakeClaude(root) } : {}), ...config.instances };
  await prepare?.(root, seeded);
  const place = { kind, root, owner, format, seeded, bot: (name = "chat") => seeded.bots[name], thread: (name = "chat") => seeded.threads[name] };
  if (kind === "node") {
    const node = await launchVerificationServer({ OMB_CODEX_SESSION_KEEP: "0", TZ: ZONE, OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", ...env },
      undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (settings, copy) => {
        Object.assign(settings, config);
        settings.instances = { ...settings.instances, ...instances };
        copyVerificationWorkspace(root, copy);
        copyFileSync(join(root, "environment-id"), join(copy, "environment-id"));
        void mkdir(join(copy, "tmp"), { recursive: true });
      }, { starter: seeded.starter, members: [seeded.starter, ...Object.values(seeded.bots)] });
    Object.assign(place, { node, url: node.info.url, dir: node.info.dataDir });
  } else {
    await writeFile(join(root, "config.json"), JSON.stringify({ ...config, instances }));
    await mkdir(join(root, "tmp"), { recursive: true });
    const rustEnv = { OMB_CLAUDE_DISPATCH: "1", OMB_CODEX_SESSION_KEEP: "0", OMB_APP_VERSION: "0.1.213", TZ: ZONE, HOME: root, PATH: process.env.PATH, ...env };
    const rust = await startRust(root, owner, rustEnv);
    Object.assign(place, { rust, url: rust.url, dir: root });
    /** Ends the server with `signal` and starts it again over the same data folder. */
    place.restartRust = async (signal) => {
      place.feed?.close();
      place.feed = null;
      place.rust.child.kill(signal);
      await waitForExit(place.rust.child, { signal, graceMs: 10_000 });
      place.rust.lines.close();
      place.rust = await startRust(root, owner, rustEnv);
      place.url = place.rust.url;
      place.desk = { origin: place.url, [ownerHeader]: owner };
      place.json = { "content-type": "application/json", ...place.desk };
    };
  }
  place.desk = { origin: place.url, [ownerHeader]: owner };
  place.json = { "content-type": "application/json", ...place.desk };
  await waitFor(async () => (await request(place.url, "/api/bots?messages=0", { headers: place.desk })).status === 200, 20_000);
  place.close = async () => {
    place.feed?.close();
    if (kind === "node") await place.node.close();
    else if (place.rust.child.exitCode === null) { await waitForExit(place.rust.child, { signal: "SIGTERM" }); place.rust.lines.close(); }
    await removeTempDir(root);
  };
  place.listen = async () => {
    place.feed = await openSse(`${place.url}/api/events?frames=thread`, { ...place.desk, "sec-fetch-site": "same-origin" });
    await place.feed.until((frame) => frame.kind === "hello");
    return place.feed;
  };
  place.send = (text, extra = {}, name = "chat") => request(place.url, `/api/bots/${place.bot(name)}/messages`, { method: "POST", headers: place.json, body: JSON.stringify({ threadId: place.thread(name), text, sendId: randomUUID(), ...extra }) });
  /** The write route for one conversation's model. */
  place.pickModel = (body, name = "chat") => request(place.url, `/api/bots/${place.bot(name)}/tasks/${place.thread(name)}`, { method: "PATCH", headers: place.json, body: JSON.stringify(body) });
  place.prompts = async () => (await readFile(join(root, "prompts.jsonl"), "utf8").catch(() => "")).split("\n").filter(Boolean).map((line) => JSON.parse(line));
  place.messages = async (name = "chat") => (await request(place.url, `/api/threads/${place.thread(name)}/messages?limit=80`, { headers: place.desk })).body.messages;
  place.bots = async () => (await request(place.url, "/api/bots?messages=0", { headers: place.desk })).body.bots;
  place.calls = async () => (await readFile(join(root, "calls.jsonl"), "utf8").catch(() => "")).split("\n").filter(Boolean).map((line) => JSON.parse(line));
  return place;
}

/** `rests`: the activities a finished turn may leave the conversation in ("waiting-on-you": the engine needs setting up). */
export const settledMessages = async (place, name = "chat", rests = ["idle"]) => {
  await waitFor(async () => {
    const task = (await place.bots()).find((bot) => bot.id === place.bot(name))?.tasks.find((one) => one.threadId === place.thread(name));
    return task && !task.busy && rests.includes(task.activity ?? "idle");
  }, 60_000);
  return place.messages(name);
};
export { DatabaseSync, assert };
