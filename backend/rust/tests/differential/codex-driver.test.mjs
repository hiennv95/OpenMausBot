// Plays the same scenario through pinned Node's Codex driver and the Rust driver (examples/codex_driver.rs) against the same
// fake app-server, and compares what the fake received (argv, environment, JSON-RPC calls), the events emitted in order,
// and the receipt the driver left on disk.
import assert from "node:assert/strict";
import { existsSync, lstatSync, mkdirSync, readFileSync, readdirSync, readlinkSync, realpathSync, writeFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { join } from "node:path";
import { test } from "node:test";
import { basePath as baseEnvPath, cleanup, play } from "./codex-driver-rig.mjs";

const turn = { threadId: "t1", text: "hello", model: "gpt-fake-default", approvalMode: "ask", system: "You are a test bot." };

/** Values that differ per run: ids, times, the temp root and the fake's process ids. */
function normalizer(result) {
  const requests = new Map();
  const text = (value) =>
    value
      .replaceAll(result.root, "<root>")
      .replaceAll(result.turnId, "<turn>")
      .replace(/codex-thread-\d+-/g, "codex-thread-<pid>-")
      .replace(/omb-codex-(?:node|rust)-\w+/g, "<root>");
  const walk = (value) => {
    if (typeof value === "string") return text(value);
    if (Array.isArray(value)) return value.map(walk);
    if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([key, inner]) => [key, walk(inner)]));
    return value;
  };
  const event = (original) => {
    const out = walk(original);
    delete out.eventId;
    delete out.createdAt;
    if (out.type === "turn.retrying") {
      const base = [1000, 3000, 8000][out.attempt - 1];
      assert.ok(out.delayMs >= base * 0.75 - 1 && out.delayMs <= base * 1.25 + 1, `retry delay ${out.delayMs} outside +-25% of ${base}`);
      out.delayMs = "<jittered>";
    }
    if (typeof out.requestId === "string") {
      if (!requests.has(out.requestId)) requests.set(out.requestId, `<request-${requests.size + 1}>`);
      out.requestId = requests.get(out.requestId);
    }
    return out;
  };
  return { event, walk };
}

/** The fake logs every process's calls; the one that got turn/start is the turn's own (Node also starts a model-catalog process). */
function turnCalls(calls) {
  const owner = (calls.find((call) => call.method === "turn/start") ?? calls.find((call) => call.method === "config/read"))?.pid;
  return calls.filter((call) => call.pid === owner).map((call) => ({ method: call.method, params: call.params }));
}

function receipts(root) {
  const dir = join(root, "data", "codex-instructions");
  if (!existsSync(dir)) return [];
  // File names hash the native thread id, which differs per run, so order by content. Key order is not part of a receipt.
  const sorted = (record) => Object.fromEntries(Object.entries(record).sort(([a], [b]) => a.localeCompare(b)));
  return readdirSync(dir)
    .map((name) => JSON.stringify(sorted(JSON.parse(readFileSync(join(dir, name), "utf8")))))
    .sort()
    .map((text) => JSON.parse(text));
}

/** What the run left in the Codex home and the data folder: kind, mode, where a link points and where it ends. Never what a login file holds. */
function files(root) {
  const out = {};
  const mark = (value) => value.replaceAll(root, "<root>");
  const visit = (dir) => {
    for (const name of readdirSync(dir).sort()) {
      const path = join(dir, name);
      const stat = lstatSync(path);
      const entry = { mode: (stat.mode & 0o7777).toString(8) };
      if (stat.isSymbolicLink()) {
        entry.link = mark(readlinkSync(path));
        try { entry.resolves = mark(realpathSync(path)); } catch { entry.resolves = null; }
      } else if (stat.isDirectory()) {
        entry.dir = true;
      } else if (name !== "auth.json") entry.size = stat.size;
      out[mark(path)] = entry;
      if (entry.dir) visit(path);
    }
  };
  // The receipts are compared on their own; Node's model-list cache under providers/engine-models is the catalog's, not a turn's.
  for (const dir of ["home/.codex", "data/providers/codex-own"]) if (existsSync(join(root, dir))) visit(join(root, dir));
  out["<data>"] = readdirSync(join(root, "data")).filter((name) => name !== "providers").sort();
  return out;
}

function view(result) {
  const { event, walk } = normalizer(result);
  const dump = result.dump ?? {};
  return {
    events: result.events.map(event),
    responses: walk(result.responses ?? []).map((response) => ({ ...response, requestId: undefined })),
    error: result.error,
    argv: walk(dump.argv),
    // What the client answered the app-server's last request with.
    decision: walk(dump.decision),
    // Whether every mounted server had reported when `turn/start` arrived.
    mcpReadyAtTurnStart: dump.mcpReadyAtTurnStart,
    env: dump.env && walk(Object.fromEntries(Object.entries(dump.env).sort())),
    calls: walk(turnCalls(result.calls)),
    receipts: walk(receipts(result.root)),
    files: files(result.root),
  };
}

async function both(scenario) {
  const node = await play("node", scenario);
  // The server computes the augmented PATH from the machine; the driver only passes on what it is given.
  const augmentedPath = node.dump?.env?.PATH;
  if (augmentedPath !== undefined) assert.ok(augmentedPath.startsWith(baseEnvPath), `Node's PATH ${augmentedPath} extends ${baseEnvPath}`);
  const rust = await play("rust", { ...scenario, augmentedPath });
  try {
    return { node: view(node), rust: view(rust) };
  } finally {
    cleanup(node);
    cleanup(rust);
  }
}

/** A login file holding obviously fake words: neither driver may read it, both only link it. */
const login = { path: "home/.codex/auth.json", content: JSON.stringify({ note: "fake sign-in words, not a login" }), mode: 0o600 };
const signedIn = { FAKE_CODEX_DUMP_TURNS_ONLY: "1" };
const isolated = `data/providers/codex-own/${createHash("sha256").update("codex-test").digest("hex")}/codex`;
const file = (path, content = "fake") => ({ path: `home/.codex/${path}`, content });
const directory = (path) => ({ path: `home/.codex/${path}`, dir: true });
const retry = { FAKE_CODEX_RETRY_SCALE: "0.001" };

const loginScenarios = {
  "signed in": { fake: signedIn, setup: [login] },
  "signed in, whole home": {
    fake: signedIn,
    setup: [login, file("config.toml", 'model = "fake"\n'), file("AGENTS.md"), file("AGENTS.override.md"), file("history.jsonl"), file("state_5.sqlite"),
      file("state_5.sqlite-wal"), file("models_cache.json"), file("auth.lock"), file("themes.json"), file("log/x.log"), file("memories/m.md"), file(".DS_Store"),
      file("skills/a/SKILL.md"), directory("plugins"), file("sessions/2026/s.jsonl"), directory("archived_sessions"), file("session_index.jsonl.lock")],
  },
  "signed in, keyring": { fake: signedIn, setup: [login, file("config.toml", 'cli_auth_credentials_store = "keyring"\n')] },
  "signed in, auto store": { fake: signedIn, setup: [login, file("config.toml", "  cli_auth_credentials_store = 'auto'\n[x]\n")] },
  "signed in, file store": { fake: signedIn, setup: [login, file("config.toml", 'cli_auth_credentials_store = "file"\n')] },
  "signed in, store named in a later section": { fake: signedIn, setup: [login, file("config.toml", '[profile]\ncli_auth_credentials_store = "keyring"\n')] },
  "signed in, home inside the data folder": {
    fake: signedIn,
    hostEnv: { CODEX_HOME: "<root>/data/own-codex" },
    setup: [{ path: "data/own-codex/auth.json", content: "fake words" }],
  },
  "signed in, dangling login": { fake: signedIn, setup: [{ path: "home/.codex/auth.json", target: "<root>/nowhere" }] },
  "signed in, login is a link": {
    fake: signedIn,
    setup: [{ path: "elsewhere/auth.json", content: "fake words" }, { path: "home/.codex/auth.json", target: "<root>/elsewhere/auth.json" }],
  },
  "signed in, earlier home": {
    fake: signedIn,
    setup: [login, file("skills/own.md"), file("plugins/.system/x"), file("cache/c"), { path: `${isolated}/skills/mine.md`, content: "mine" },
      { path: `${isolated}/plugins/.system/y`, content: "rebuilt" }, { path: `${isolated}/sessions`, target: "<root>/home/.codex/sessions" },
      { path: `${isolated}/history.jsonl`, target: "<root>/home/.codex/history.jsonl" }, { path: `${isolated}/cache`, target: "<root>/elsewhere" },
      { path: `${isolated}/mcp-oauth-locks/held.lock`, content: "" }, { path: `${isolated}/log/own.log`, content: "own" }, file("mcp-oauth-locks/.coordination.lock")],
  },
  "signed in, earlier home with its own login": {
    fake: signedIn,
    setup: [login, file("skills/a.md"), { path: `${isolated}/auth.json`, content: "other fake words", mode: 0o600 }],
  },
  "signed in, earlier home links the login": {
    fake: signedIn,
    setup: [login, { path: `${isolated}/auth.json`, target: "<root>/home/.codex/auth.json" }],
  },
  "signed out with a login file": { fake: { ...signedIn, FAKE_CODEX_MODE: "logged-out" }, setup: [login] },
  "login account unreadable": { fake: { ...signedIn, FAKE_CODEX_ACCOUNT_MODE: "error" }, setup: [login] },
  "login account unnamed": { fake: { ...signedIn, FAKE_CODEX_ACCOUNT_MODE: "none" }, setup: [login] },
  "login account hangs": { fake: { ...signedIn, FAKE_CODEX_ACCOUNT_MODE: "hang" }, setup: [login] },
  "missing bearer, one launch": { fake: { ...signedIn, ...retry, FAKE_CODEX_MISSING_BEARER: "1" }, setup: [login] },
  "missing bearer, every launch": { fake: { ...signedIn, ...retry, FAKE_CODEX_MISSING_BEARER: "9" }, setup: [login] },
  "sign-in refused with a login": { fake: { ...signedIn, ...retry, FAKE_CODEX_MODE: "signin-refused" }, setup: [login] },
  "sign-in refused, API key login": { fake: { ...signedIn, ...retry, FAKE_CODEX_MODE: "signin-refused", FAKE_CODEX_ACCOUNT_MODE: "api-key" }, setup: [login] },
};

const notes = { command: "fake-notes-server", args: ["--stdio", "--quiet"], env: { NOTES_KEY: "fake words, not a key", NPM_CONFIG_LOGLEVEL: "error", LC_ALL: "C", HOME: "/nowhere" } };
const mounted = (custom, extra = {}) => ({ fake: { FAKE_CODEX_MCP_READY_MS: "150", ...extra }, turn: { integrations: { custom } } });
const own = (name, token) => ({ command: "fake-backend", args: ["mcp", name], env: { ELECTRON_RUN_AS_NODE: "1", OMB_HARNESS_URL: "http://127.0.0.1:1", [`OMB_${name.toUpperCase()}_TOKEN`]: token, OMB_BOT_ID: "bot-1" } });
const harness = (...names) => Object.fromEntries(names.map((name) => [name, own(name, `fake ${name} words`)]));
const mcpScenarios = {
  "own servers: agents, data and phone": { fake: { FAKE_CODEX_MCP_READY_MS: "100" }, turn: { integrations: harness("agents", "data", "phone") } },
  "own servers: agents only": { turn: { integrations: harness("agents") } },
  "own servers: phone and agents, listed phone first": { turn: { integrations: { phone: own("phone", "fake phone words"), agents: own("agents", "fake agents words") } } },
  "own servers and a person's own": { fake: { FAKE_CODEX_MCP_READY_MS: "100" }, turn: { integrations: { ...harness("agents", "phone"), custom: { notes } } } },
  "own servers, resume": { fake: { FAKE_CODEX_MODE: "resume", FAKE_CODEX_MCP_READY_MS: "100" }, turn: { integrations: harness("agents", "data"), resumeCursor: "codex-thread-resume" } },
  "own servers, one failed to start": { fake: { FAKE_CODEX_MCP_FAILED: "agents" }, turn: { integrations: harness("agents", "data") } },
  "own servers, a shell exclusion list": { fake: { FAKE_CODEX_SHELL_ENVIRONMENT_POLICY: JSON.stringify({ exclude: ["SECRET_*"] }) }, turn: { integrations: harness("agents") } },
  "mcp mount": mounted({ notes }),
  "mcp mount, two servers": mounted({ notes, "second-one": { command: "other", args: [], env: { OTHER_KEY: "more fake words", ELECTRON_RUN_AS_NODE: "1" } } }, { FAKE_CODEX_MCP_STAGGER: "1" }),
  "mcp mount, no variables": mounted({ plain: { command: "plain", args: ["a b", "c\"d"], env: {} } }),
  "mcp mount, resume": { ...mounted({ notes }), turn: { integrations: { custom: { notes } }, resumeCursor: "codex-thread-resume" }, fake: { FAKE_CODEX_MODE: "resume", FAKE_CODEX_MCP_READY_MS: "100" } },
  "mcp mount, a shell exclusion list": mounted({ notes }, { FAKE_CODEX_SHELL_ENVIRONMENT_POLICY: JSON.stringify({ exclude: ["SECRET_*", "NOTES_KEY"] }) }),
  "mcp mount, a shell filter table": mounted({ notes }, { FAKE_CODEX_SHELL_ENVIRONMENT_POLICY: JSON.stringify({ filters: { "AWS_*": "exclude", notes_key: "include", "OK_*": "include" } }) }),
  "mcp mount, a shell policy of both kinds": mounted({ notes }, { FAKE_CODEX_SHELL_ENVIRONMENT_POLICY: JSON.stringify({ exclude: ["A"], filters: { B: "exclude" } }) }),
  "mcp mount, a shell policy that is not a table": mounted({ notes }, { FAKE_CODEX_SHELL_ENVIRONMENT_POLICY: JSON.stringify("oops") }),
  "mcp mount, a server that is switched off in config": mounted({ notes }, { FAKE_CODEX_MCP_CONFIG: JSON.stringify({ notes: { enabled: false } }) }),
  "mcp server failed to start": mounted({ notes }, { FAKE_CODEX_MCP_FAILED: "notes" }),
  "team tools failed to start": { fake: { FAKE_CODEX_MCP_FAILED: "agents" } },
};

const pictures = [{ path: "<root>/work/one.png", mime: "image/png" }, { path: "<root>/work/two.jpg", mime: "image/jpeg" }];
const pictureFiles = [{ path: "work/one.png", content: "fake picture words" }, { path: "work/two.jpg", content: "more fake picture words" }];
const rollout = { path: "rollout.jsonl", content: `${JSON.stringify({ type: "response_item", payload: { type: "function_call_output", output: "unsupported call: before_the_turn" } })}\n` };
const skillFiles = [{ path: "data/skill-state/bot-1/native-skills.json", content: JSON.stringify({ off: ["alpha", "beta", "gone"] }) },
  { path: "home/.codex/skills/alpha/SKILL.md", content: "a" }, { path: "home/.agents/skills/beta/SKILL.md", content: "b" }, { path: "home/.agents/skills/alpha/SKILL.md", content: "c" }];
const turnExtras = {
  "images": { setup: pictureFiles, turn: { images: pictures }, nodeTurn: {}, rustTurn: {} },
  "images, no text": { setup: pictureFiles, turn: { text: "", images: pictures.slice(0, 1) } },
  "images, a missing file": { turn: { images: [{ path: "<root>/work/none.png", mime: "image/png" }] } },
  "images, a folder": { setup: [{ path: "work/dir.png/inside", content: "x" }], turn: { images: [{ path: "<root>/work/dir.png", mime: "image/png" }] } },
  "patch progress": { fake: { FAKE_CODEX_PATCH_BYTES: "2048" } },
  "unsupported call notice": { setup: [rollout], fake: { FAKE_CODEX_ROLLOUT: "<root>/rollout.jsonl" } },
  "unsupported call notice, resumed": { setup: [rollout], fake: { FAKE_CODEX_MODE: "resume", FAKE_CODEX_ROLLOUT: "<root>/rollout.jsonl" }, turn: { resumeCursor: "codex-thread-resume" } },
  "unsupported call, no rollout file": { fake: { FAKE_CODEX_ROLLOUT: "<root>/missing.jsonl" } },
  "native skills denied": { setup: skillFiles, nodeTurn: { botId: "bot-1" }, rustTurn: { deniedNativeSkills: { names: ["alpha", "beta", "gone"], origins: [] } } },
  "native skills denied, none on disk": { nodeTurn: { botId: "bot-1" }, rustTurn: { deniedNativeSkills: { names: ["alpha"], origins: [] } } },
  "native skills denied, with no engine images": { setup: skillFiles, turn: { noEngineImages: true }, nodeTurn: { botId: "bot-1" }, rustTurn: { deniedNativeSkills: { names: ["alpha", "beta", "gone"], origins: [] } } },
};

const elicit = (params, decision) => ({
  fake: { FAKE_CODEX_MODE: "approval", FAKE_CODEX_APPROVAL_REQUEST: JSON.stringify({ method: "mcpServer/elicitation/request", params: { serverName: "example", mode: "form", message: "Fill this in", ...params } }) },
  ...(decision ? { reactions: [{ when: { type: "request.opened" }, do: "respond", decision }] } : {}),
});
const answer = (message) => ({ behavior: "answer", message });
const blocks = (...pairs) => pairs.map(([asked, given]) => `Q: ${asked}\nA: ${given}`).join("\n\n");
const text = { type: "string" };
const richSchema = {
  type: "object",
  properties: {
    name: { type: "string", title: "The name", description: "what to call it", minLength: 2, maxLength: 8 },
    count: { type: "integer", minimum: 1, maximum: 10 },
    ratio: { type: "number" },
    sure: { type: "boolean" },
    color: { type: "string", enum: [" red", "blue"] },
    note: { type: "string", maxLength: 5 },
  },
  required: ["name", "count", "sure", "color"],
};
const richAnswer = (over = {}) => {
  const given = { "name: what to call it": "Atlas", count: "3", ratio: "0.5", sure: "true", color: "red", note: "hi", ...over };
  return answer(blocks(...Object.entries(given).filter(([, value]) => value !== null)));
};
const patterned = (pattern) => ({ type: "object", properties: { code: { type: "string", pattern } }, required: ["code"] });
const approvalSchema = (values, key = "enum") => ({ type: "object", properties: { approval: { type: "string", [key]: values } }, required: ["approval"] });
const elicitations = {
  "form answered": { fake: { FAKE_CODEX_MODE: "mcp-form" }, reactions: [{ when: { type: "request.opened" }, do: "respond", decision: answer("Q: project\nA: Atlas") }] },
  "form answered flat": { fake: { FAKE_CODEX_MODE: "mcp-form" }, reactions: [{ when: { type: "request.opened" }, do: "respond", decision: answer("Atlas") }] },
  "form dismissed": { fake: { FAKE_CODEX_MODE: "mcp-form" }, reactions: [{ when: { type: "request.opened" }, do: "respond", decision: answer("The user closed this question without answering. Use your best judgment and continue.") }] },
  "form denied": { fake: { FAKE_CODEX_MODE: "mcp-form" }, reactions: [{ when: { type: "request.opened" }, do: "respond", decision: { behavior: "deny" } }] },
  "form allowed is declined": { fake: { FAKE_CODEX_MODE: "mcp-form" }, reactions: [{ when: { type: "request.opened" }, do: "respond", decision: { behavior: "allow" } }] },
  "form interrupted while open": { fake: { FAKE_CODEX_MODE: "mcp-form" }, reactions: [{ when: { type: "request.opened" }, do: "interrupt" }] },
  "form rich answered": elicit({ requestedSchema: richSchema }, richAnswer()),
  "form rich hex integer": elicit({ requestedSchema: richSchema }, richAnswer({ count: "0x5" })),
  "form rich json answers": elicit({ requestedSchema: richSchema }, answer('The user answered your questions.\n\nAnswers (JSON):\n' + JSON.stringify([["name: what to call it", "Atlas"], ["count", " 7 "], ["sure", "false"], ["color", "blue"]]))),
  "form rich optional left out": elicit({ requestedSchema: richSchema }, richAnswer({ ratio: null, note: null })),
  "form rich required left out": elicit({ requestedSchema: richSchema }, richAnswer({ count: null })),
  "form rich integer fraction": elicit({ requestedSchema: richSchema }, richAnswer({ count: "2.5" })),
  "form rich above limit": elicit({ requestedSchema: richSchema }, richAnswer({ count: "11" })),
  "form rich too short": elicit({ requestedSchema: richSchema }, richAnswer({ "name: what to call it": "A" })),
  "form rich not a boolean": elicit({ requestedSchema: richSchema }, richAnswer({ sure: "maybe" })),
  "form rich not a choice": elicit({ requestedSchema: richSchema }, richAnswer({ color: "green" })),
  "form rich not a number": elicit({ requestedSchema: richSchema }, richAnswer({ ratio: "half" })),
  "form pattern matches": elicit({ requestedSchema: patterned("^[a-z]{3}-\\d+$") }, answer("abc-42")),
  "form pattern misses": elicit({ requestedSchema: patterned("^[a-z]{3}-\\d+$") }, answer("abcd-42")),
  "form pattern nested": elicit({ requestedSchema: patterned("(ab)+") }),
  "form pattern two unbounded": elicit({ requestedSchema: patterned("a+b+") }),
  "form pattern broken": elicit({ requestedSchema: patterned("[") }),
  "form secret field": elicit({ requestedSchema: { type: "object", properties: { apiKey: text }, required: ["apiKey"] } }),
  "form write-only field": elicit({ requestedSchema: { type: "object", properties: { thing: { type: "string", writeOnly: true } } } }),
  "form url mode": elicit({ mode: "url", url: "https://example.test/x" }),
  "form nested field": elicit({ requestedSchema: { type: "object", properties: { thing: { type: "object", properties: { a: text } } } } }),
  "form too many fields": elicit({ requestedSchema: { type: "object", properties: Object.fromEntries(["a", "b", "c", "d", "e", "f", "g"].map((key) => [key, text])) } }),
  "form no fields": elicit({ requestedSchema: { type: "object", properties: {} } }),
  "form required without property": elicit({ requestedSchema: { type: "object", properties: { a: text }, required: ["b"] } }),
  "form same question twice": elicit({ requestedSchema: { type: "object", properties: { a: { type: "string", description: "x" }, "a: x": text } } }),
  "form enum trims alike": elicit({ requestedSchema: { type: "object", properties: { a: { type: "string", enum: ["x", " x"] } } } }),
  "form without server or message": elicit({ serverName: undefined, message: undefined, requestedSchema: { type: "object", properties: { a: text } } }, answer("fine")),
  "app access allowed": { fake: { FAKE_CODEX_MODE: "mcp-app-approval" }, reactions: [{ when: { type: "request.opened" }, do: "respond", decision: { behavior: "allow" } }] },
  "app access denied": { fake: { FAKE_CODEX_MODE: "mcp-app-approval" }, reactions: [{ when: { type: "request.opened" }, do: "respond", decision: { behavior: "deny" } }] },
  "app access interrupted while open": { fake: { FAKE_CODEX_MODE: "mcp-app-approval" }, reactions: [{ when: { type: "request.opened" }, do: "interrupt" }] },
  "app access legacy tool call": { fake: { FAKE_CODEX_MODE: "mcp-elicitation" }, reactions: [{ when: { type: "request.opened" }, do: "respond", decision: { behavior: "allow" } }] },
  "app access named in meta, no message": elicit({ message: undefined, _meta: { target: { name: "Notes" } }, requestedSchema: approvalSchema(["Allow", "session"]) }, { behavior: "allow" }),
  "app access named by message only": elicit({ message: "allow chatgpt to use  Maps ?", requestedSchema: approvalSchema([{ const: " accept-once " }], "oneOf") }, { behavior: "allow" }),
  "app access only lasting choices": elicit({ message: "Allow ChatGPT to use Safari?", _meta: { app_name: "Safari" }, requestedSchema: approvalSchema(["session", "always"]) }, answer("session")),
  "app access no app name": elicit({ message: "Let it run", requestedSchema: approvalSchema(["once"]) }, answer("once")),
  "app access two required": elicit({ _meta: { app_name: "Mail" }, requestedSchema: { type: "object", properties: { a: { type: "string", enum: ["approved"] }, b: { type: "string", enum: ["once", "always"] } }, required: ["a", "b"] } }, { behavior: "allow" }),
  "app access too many required": elicit({ _meta: { app_name: "Mail" }, requestedSchema: { type: "object", properties: Object.fromEntries("abcdefghi".split("").map((key) => [key, { type: "string", enum: ["once"] }])), required: "abcdefghi".split("") } }),
};

const chat = "Earlier we talked.\n\nhello";
const lost = (extra = {}) => ({ turn: { resumeCursor: "codex-thread-gone", recoveryText: chat, ...extra.turn }, ...(extra.fake ? { fake: extra.fake } : {}) });
const refusedResume = (error, turnExtra = {}) => lost({ fake: { FAKE_CODEX_RESUME_ERROR: JSON.stringify(error) }, turn: turnExtra });
const receipt = (cursor, content) => ({ path: `data/codex-instructions/${createHash("sha256").update(JSON.stringify(["t1", cursor])).digest("hex")}.sha256`, content: JSON.stringify(content) });
const olderBlock = { instructions: "a".repeat(64), injected: 85_000 };
const rebuilds = {
  "rebuild missing thread": lost(),
  "rebuild missing thread, no chat to rebuild from": { turn: { resumeCursor: "codex-thread-gone" } },
  "rebuild missing thread, blank chat": lost({ turn: { recoveryText: "  " } }),
  "rebuild missing thread, chat is the message": lost({ turn: { recoveryText: "hello" } }),
  "rebuild archived, unarchive refused": lost({ fake: { FAKE_CODEX_MODE: "resume", FAKE_CODEX_ARCHIVED: "unarchive-fails" } }),
  "rebuild archived, unarchived": lost({ fake: { FAKE_CODEX_MODE: "resume", FAKE_CODEX_ARCHIVED: "1" }, turn: { resumeCursor: "codex-thread-old" } }),
  "rebuild thread held by another app": refusedResume({ code: -32000, message: "thread codex-thread-gone already has an active writer" }),
  "thread held by another app, no chat": { fake: { FAKE_CODEX_RESUME_ERROR: JSON.stringify({ code: -32000, message: "thread codex-thread-gone already has an active writer" }) }, turn: { resumeCursor: "codex-thread-gone" } },
  "rebuild other provider (data)": refusedResume({ code: -32600, message: "This chat uses custom, but your current provider is magpie.", data: { type: "modelProviderMismatch" } }),
  "rebuild other provider (words)": refusedResume({ code: -32603, message: "failed to load configuration: Cannot change this thread's model provider from `a` to `b` on resume." }),
  "rebuild encrypted content refused": refusedResume({ code: -32600, message: "invalid_encrypted_content: could not verify" }),
  "rebuild only once": { ...refusedResume({ code: -32600, message: "no rollout found for thread id codex-thread-gone" }), fake: { FAKE_CODEX_RESUME_ERROR: JSON.stringify({ code: -32600, message: "no rollout found for thread id codex-thread-gone" }), FAKE_CODEX_START_ERROR: JSON.stringify({ code: -32603, message: "503: unavailable" }), FAKE_CODEX_RETRY_SCALE: "0.001" } },
  "resume refused for another reason": refusedResume({ code: -32603, message: "boom" }),
  "rebuild cold ephemeral": lost({ turn: { ephemeral: true, resumeCursor: "codex-thread-resume" }, fake: { FAKE_CODEX_MODE: "resume" } }),
  "rebuild cold ephemeral, no chat": { turn: { ephemeral: true, resumeCursor: "codex-thread-resume" }, fake: { FAKE_CODEX_MODE: "resume" } },
  "instructions overflow, fresh session": { setup: [receipt("codex-thread-resume", olderBlock)], turn: { resumeCursor: "codex-thread-resume", recoveryText: chat, system: "You are a test bot, changed." }, fake: { FAKE_CODEX_MODE: "resume", FAKE_CODEX_RETRY_SCALE: "0.001" } },
  "instructions overflow, no chat": { setup: [receipt("codex-thread-resume", olderBlock)], turn: { resumeCursor: "codex-thread-resume", system: "You are a test bot, changed." }, fake: { FAKE_CODEX_MODE: "resume" } },
  "instructions under the limit": { setup: [receipt("codex-thread-resume", { ...olderBlock, injected: 1_000 })], turn: { resumeCursor: "codex-thread-resume", recoveryText: chat, system: "You are a test bot, changed." }, fake: { FAKE_CODEX_MODE: "resume" } },
  "instructions unsupported, fresh session": { setup: [receipt("codex-thread-resume", { instructions: "a".repeat(64) })], turn: { resumeCursor: "codex-thread-resume", recoveryText: chat }, fake: { FAKE_CODEX_MODE: "instructions-unsupported", FAKE_CODEX_RETRY_SCALE: "0.001" } },
  "instructions unknown variant, fresh session": { setup: [receipt("codex-thread-resume", { instructions: "a".repeat(64) })], turn: { resumeCursor: "codex-thread-resume", recoveryText: chat }, fake: { FAKE_CODEX_MODE: "instructions-unknown-variant", FAKE_CODEX_RETRY_SCALE: "0.001" } },
  "instructions unsupported, no chat": { setup: [receipt("codex-thread-resume", { instructions: "a".repeat(64) })], turn: { resumeCursor: "codex-thread-resume" }, fake: { FAKE_CODEX_MODE: "instructions-unsupported" } },
};


const sha = (text) => createHash("sha256").update(text).digest("hex");
const slice16 = (text) => sha(text).slice(0, 16);
const persona = "You are a test bot.";
const rules = "\n\nRules: be brief.";
const reply = "\n\nReply: plain.";
const rosterText = "\n\nTeam roster: Ann.";
const stable = persona + rules + rosterText + reply;
const layout = [["persona", persona.length, "Identity"], ["rules", rules.length, "Rules"], ["roster", rosterText.length, "Team roster"], ["reply", reply.length, "Reply"]];
const split = (extra = {}) => ({ system: stable, systemStable: stable, systemVolatile: "\n\nToday: Monday.", systemRoster: rosterText, systemStableLayout: layout, ...extra });
const keyed = (text) => text.replace(rosterText, "");
const sections = (rulesText, replyText = reply) => ({ persona: slice16(persona), rules: slice16(rulesText), reply: slice16(replyText) });
const oldRules = "\n\nRules: be long.";
const splitScenarios = {
  "split prompt, first turn": { turn: split() },
  "split prompt, resumed unchanged": { setup: [receipt("codex-thread-resume", { instructions: sha(keyed(stable)), volatile: sha("\n\nToday: Monday."), roster: sha(rosterText), injected: 100, sections: sections(rules) })], turn: { ...split(), resumeCursor: "codex-thread-resume" }, fake: { FAKE_CODEX_MODE: "resume" } },
  "split prompt, resumed, volatile changed": { setup: [receipt("codex-thread-resume", { instructions: sha(keyed(stable)), volatile: sha("older"), roster: sha(rosterText), injected: 100, sections: sections(rules) })], turn: { ...split(), resumeCursor: "codex-thread-resume" }, fake: { FAKE_CODEX_MODE: "resume" } },
  "split prompt, resumed, volatile cleared": { setup: [receipt("codex-thread-resume", { instructions: sha(keyed(stable)), volatile: sha("older"), roster: sha(rosterText), injected: 100, sections: sections(rules) })], turn: { ...split({ systemVolatile: "" }), resumeCursor: "codex-thread-resume" }, fake: { FAKE_CODEX_MODE: "resume" } },
  "split prompt, resumed, roster changed": { setup: [receipt("codex-thread-resume", { instructions: sha(keyed(stable)), volatile: sha("\n\nToday: Monday."), roster: sha("\n\nTeam roster: Bo."), injected: 100, sections: sections(rules) })], turn: { ...split(), resumeCursor: "codex-thread-resume" }, fake: { FAKE_CODEX_MODE: "resume" } },
  "split prompt, resumed, one section changed": { setup: [receipt("codex-thread-resume", { instructions: sha(keyed(persona + oldRules + reply)), volatile: sha("\n\nToday: Monday."), roster: sha(rosterText), injected: 100, sections: sections(oldRules), openings: { [slice16(oldRules)]: ["Rules", "Rules: be long."] } })], turn: { ...split(), resumeCursor: "codex-thread-resume" }, fake: { FAKE_CODEX_MODE: "resume" } },
  "split prompt, resumed, changed without layout": { setup: [receipt("codex-thread-resume", { instructions: sha("older"), volatile: sha("\n\nToday: Monday."), roster: sha(rosterText), injected: 100 })], turn: { ...split({ systemStableLayout: undefined }), resumeCursor: "codex-thread-resume" }, fake: { FAKE_CODEX_MODE: "resume" } },
  "split prompt, mention turn": { setup: [receipt("codex-thread-resume", { instructions: sha(keyed(stable)), volatile: sha("\n\nToday: Monday."), roster: sha(rosterText), injected: 100, sections: sections(rules) })], turn: { ...split({ mentionTurn: true }), resumeCursor: "codex-thread-resume" }, fake: { FAKE_CODEX_MODE: "resume" } },
};


const big = "You are a long test bot. ".repeat(60);
const moved = big + reply + rules;
const movedLayout = [["persona", big.length, "Identity"], ["reply", reply.length, "Reply"], ["rules", rules.length, "Rules"]];
const flat = { systemRoster: "", systemStableLayout: movedLayout };
const three = big + oldRules + reply;
const threeSections = { persona: slice16(big), rules: slice16(oldRules), reply: slice16(reply) };
const second = "\n\nExtra: keep.";
const fourSections = { persona: slice16(big), reply: slice16(reply), rules: slice16(oldRules), extra: slice16(second) };
const orderScenarios = {
  "split prompt, sections reordered and one changed": { setup: [receipt("codex-thread-resume", { instructions: sha(three), volatile: sha("v"), injected: 100, sections: threeSections, openings: { [slice16(oldRules)]: ["Rules", "Rules: be long."] } })], turn: { ...split(flat), system: moved, systemStable: moved, systemVolatile: "v", resumeCursor: "codex-thread-resume" }, fake: { FAKE_CODEX_MODE: "resume" } },
  "split prompt, two sections withdrawn out of prompt order": { setup: [receipt("codex-thread-resume", { instructions: sha(big + reply + oldRules + second), volatile: sha("v"), injected: 100, sections: fourSections, openings: { [slice16(oldRules)]: ["Rules", "Rules: be long."], [slice16(second)]: ["Extra", "Extra: keep."] } })], turn: { ...split({ systemRoster: "", system: big + reply, systemStable: big + reply, systemVolatile: "v", systemStableLayout: [["persona", big.length, "Identity"], ["reply", reply.length, "Reply"]] }), resumeCursor: "codex-thread-resume" }, fake: { FAKE_CODEX_MODE: "resume" } },
};

const scenarios = {
  ...splitScenarios,
  ...orderScenarios,
  ...rebuilds,
  ...elicitations,
  ...turnExtras,
  ...loginScenarios,
  ...mcpScenarios,
  happy: {},
  stream: { fake: { FAKE_CODEX_MODE: "stream" } },
  resume: { fake: { FAKE_CODEX_MODE: "resume" }, turn: { resumeCursor: "codex-thread-resume" } },
  "approval allow": {
    fake: { FAKE_CODEX_MODE: "approval" },
    reactions: [{ when: { type: "request.opened" }, do: "respond", decision: { behavior: "allow" } }],
  },
  "approval deny": {
    fake: { FAKE_CODEX_MODE: "approval" },
    reactions: [{ when: { type: "request.opened" }, do: "respond", decision: { behavior: "deny", message: "no" } }],
  },
  "approval allow (current method)": {
    fake: { FAKE_CODEX_MODE: "approval", FAKE_CODEX_APPROVAL_REQUEST: JSON.stringify({ method: "item/commandExecution/requestApproval", params: { command: "rm -rf scratch", cwd: "/tmp" } }) },
    reactions: [{ when: { type: "request.opened" }, do: "respond", decision: { behavior: "allow" } }],
  },
  "approval deny (current method)": {
    fake: { FAKE_CODEX_MODE: "approval", FAKE_CODEX_APPROVAL_REQUEST: JSON.stringify({ method: "item/commandExecution/requestApproval", params: { command: "rm -rf scratch", cwd: "/tmp" } }) },
    reactions: [{ when: { type: "request.opened" }, do: "respond", decision: { behavior: "deny" } }],
  },
  "full access": { fullAuto: true, turn: { approvalMode: "full" } },
  "unauthorized": { fake: { FAKE_CODEX_MODE: "unauthorized" } },
  "usage limit": { fake: { FAKE_CODEX_MODE: "usage-limit" }, hostEnv: { TZ: "America/New_York" } },
  "legacy error": { fake: { FAKE_CODEX_MODE: "legacy-error" } },
  "logged out": { fake: { FAKE_CODEX_MODE: "logged-out" } },
  "early tool error": { fake: { FAKE_CODEX_MODE: "early-tool-error" } },
  "retry then complete": { fake: { FAKE_CODEX_LAUNCH_CRASHES: "1", FAKE_CODEX_RETRY_SCALE: "0.001" } },
  question: {
    fake: { FAKE_CODEX_MODE: "question" },
    reactions: [{ when: { type: "request.opened" }, do: "respond", decision: { behavior: "answer", message: "Yes" } }],
  },
  "multi question": {
    fake: { FAKE_CODEX_MODE: "multi-question" },
    reactions: [{ when: { type: "request.opened" }, do: "respond", decision: { behavior: "answer", message: "Ship today?: No\nWho reviews?: Lin" } }],
  },
  "question denied": {
    fake: { FAKE_CODEX_MODE: "question" },
    reactions: [{ when: { type: "request.opened" }, do: "respond", decision: { behavior: "deny" } }],
  },
  "mixed question": {
    fake: { FAKE_CODEX_MODE: "mixed-question" },
    reactions: [{ when: { type: "request.opened" }, do: "respond", decision: { behavior: "answer", message: "Lin" } }],
  },
  "empty question": { fake: { FAKE_CODEX_MODE: "empty-question" } },
  "malformed question": { fake: { FAKE_CODEX_MODE: "malformed-question" } },
  "permissions approval": {
    fake: { FAKE_CODEX_MODE: "permissions-approval" },
    reactions: [{ when: { type: "request.opened" }, do: "respond", decision: { behavior: "allow" } }],
  },
  "late request": { fake: { FAKE_CODEX_MODE: "late-request" } },
  "launch killed": { fake: { FAKE_CODEX_LAUNCH_KILLS: "1", FAKE_CODEX_RETRY_SCALE: "0.001" } },
  "launch silent": { fake: { FAKE_CODEX_LAUNCH_SILENT: "1", FAKE_CODEX_RETRY_SCALE: "0.001" } },
  "retry exhausted": { fake: { FAKE_CODEX_LAUNCH_CRASHES: "9", FAKE_CODEX_RETRY_SCALE: "0.001" } },
  "turn killed": { fake: { FAKE_CODEX_DIE_ON_TURN: "1" } },
  "safety completion": { fake: { FAKE_CODEX_MODE: "safety-completion" } },
  "safety notification": { fake: { FAKE_CODEX_MODE: "safety-notification" } },
  "signin refused": { fake: { FAKE_CODEX_MODE: "signin-refused", FAKE_CODEX_RETRY_SCALE: "0.001" } },
  "missing bearer": { fake: { FAKE_CODEX_MISSING_BEARER: "1", FAKE_CODEX_RETRY_SCALE: "0.001" } },
  "config error": { fake: { FAKE_CODEX_MODE: "config-read-error" } },
  "invalid encrypted": { fake: { FAKE_CODEX_MODE: "invalid-encrypted-content" }, turn: { resumeCursor: "codex-thread-old" } },
  "resume archived": { fake: { FAKE_CODEX_MODE: "resume", FAKE_CODEX_ARCHIVED: "1" }, turn: { resumeCursor: "codex-thread-old" } },
  interrupt: {
    gated: true,
    reactions: [{ when: { type: "item.started", itemType: "tool" }, do: "interrupt" }],
  },
  "interrupt ignored": {
    gated: true,
    fake: { FAKE_CODEX_INTERRUPT_SILENT: "1", FAKE_CODEX_INTERRUPT_GRACE_MS: "100" },
    reactions: [{ when: { type: "item.started", itemType: "tool" }, do: "interrupt" }],
  },
  steer: {
    gated: true,
    reactions: [{ when: { type: "item.started", itemType: "tool" }, do: "steer", text: "also this", release: true }],
  },
  "steer hangs": {
    gated: true,
    fake: { FAKE_CODEX_STEER_HANG: "1", FAKE_CODEX_STEER_TIMEOUT_MS: "200" },
    reactions: [{ when: { type: "item.started", itemType: "tool" }, do: "steer", text: "also this", release: true }],
  },
  "async question": { fake: { FAKE_CODEX_MODE: "async-question" } },
  "safety block": { fake: { FAKE_CODEX_MODE: "safety-rpc" } },
  "start error": { fake: { FAKE_CODEX_START_ERROR: JSON.stringify({ code: -32603, message: "503: unavailable" }), FAKE_CODEX_RETRY_SCALE: "0.001" } },
};

/** What both drivers produced (the two are equal here), with what names this machine left out. */
function writeEvidence(dir, name, compared) {
  const scrubbed = structuredClone(compared);
  if (scrubbed.env) {
    scrubbed.env.PATH = "<path>";
    scrubbed.env.OMB_VERIFY_UPSTREAM_SOURCE = "<upstream source>";
    delete scrubbed.env.__CF_USER_TEXT_ENCODING;
  }
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, `${name.replaceAll(/[^a-z0-9]+/gi, "-").toLowerCase()}.json`), `${JSON.stringify(scrubbed, null, 2)}\n`);
}

const only = process.env.CODEX_DRIVER_ONLY;
for (const [name, scenario] of Object.entries(scenarios).filter(([name]) => !only || name === only || (process.env.CODEX_DRIVER_PREFIX && name.startsWith(only)))) {
  test(`codex driver: ${name} matches Node`, async () => {
    const { node, rust } = await both({ ...scenario, turn: { ...turn, ...scenario.turn } });
    assert.deepEqual(rust, node);
    if (process.env.CODEX_DRIVER_EVIDENCE) writeEvidence(process.env.CODEX_DRIVER_EVIDENCE, name, rust);
  });
}
