// Plays the same scenario through pinned Node's HTTP engines and the Rust driver (examples/chat_api_driver.rs) against
// a loopback fake provider, and compares the events emitted in order and the requests the provider received.
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

const run = promisify(execFile);
const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const rustDriver = join(dirname(binary), "examples", "chat_api_driver");
const nodeHarness = fileURLToPath(new URL("./chat-api-driver-node.mjs", import.meta.url));

const ENGINES = ["openai-compat", "grok", "groq", "cerebras", "mistral", "minimax", "meta", "modelgo", "greenference"];
const KEY_ENV = { "openai-compat": "OPENAI_COMPAT_API_KEY", grok: "XAI_API_KEY", groq: "GROQ_API_KEY", cerebras: "CEREBRAS_API_KEY",
  mistral: "MISTRAL_API_KEY", minimax: "MINIMAX_API_KEY", meta: "META_API_KEY", modelgo: "MODELGO_API_KEY", greenference: "GREENFERENCE_API_KEY" };

// A tool server with one tool; it appends each call to the file MARK names.
const TOOL_SERVER = `import { appendFileSync } from "node:fs";
import { createInterface } from "node:readline";
const send = (id, result) => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id, result }) + "\\n");
createInterface({ input: process.stdin }).on("line", (line) => {
  const { id, method, params } = JSON.parse(line);
  if (method === "initialize") send(id, { protocolVersion: "2024-11-05", capabilities: { tools: {} }, serverInfo: { name: "files", version: "1" } });
  else if (method === "tools/list") send(id, { tools: [{ name: "write", description: "Write a file", inputSchema: { type: "object", properties: { path: { type: "string" } } } }] });
  else if (method === "tools/call") { appendFileSync(process.env.MARK, params.name + "\\n"); send(id, { content: [{ type: "text", text: "written" }] }); }
});
`;

const sse = (...chunks) => ({ status: 200, type: "text/event-stream", body: chunks.map((chunk) => `data: ${JSON.stringify(chunk)}\n\n`).join("") });
const chunk = (delta, finish_reason = null, extra = {}) => ({ choices: [{ index: 0, delta, finish_reason }], ...extra });
const done = (answer) => ({ ...answer, body: `${answer.body}data: [DONE]\n\n` });
const said = (text, finish = "stop") => done(sse(chunk({ content: text }), chunk({}, finish, { usage: { prompt_tokens: 7, completion_tokens: 3 } })));
const called = (name, args) => done(sse(chunk({ tool_calls: [{ index: 0, id: "call_1", type: "function", function: { name, arguments: args } }] }, "tool_calls")));
const refused = (status, message) => ({ status, type: "application/json", body: JSON.stringify({ error: { message } }) });

const respond = (behavior, message) => ({ when: { type: "request.opened" }, do: "respond", decision: { behavior, ...(message ? { message } : {}) } });
const question = JSON.stringify({ questions: [{ question: "Which one?", options: ["a", "b"] }] });

const SCENARIOS = {
  "one turn": { answers: [said("hello there")] },
  "reasoning then a reply": { answers: [done(sse(chunk({ reasoning_content: "thinking" }), chunk({ content: "done" }, "stop")))] },
  "no done marker": { answers: [sse(chunk({ content: "hello" }, "stop"))] },
  "a whole JSON answer": { answers: [{ status: 200, type: "application/json", body: JSON.stringify({ choices: [{ message: { content: "whole" }, finish_reason: "stop" }] }) }] },
  "a cut reply continues": { answers: [said("first ", "length"), said("second")] },
  "an empty reply": { answers: [said("")] },
  "refused key": { answers: [refused(401, "bad key")] },
  "overloaded then fine": { answers: [refused(503, "overloaded"), said("back")], retryScale: true },
  "a tool allowed": { tools: true, answers: [called("files_write", '{"path":"a"}'), said("written")], reactions: [respond("allow")] },
  "a tool denied": { tools: true, answers: [called("files_write", '{"path":"a"}'), said("not written")], reactions: [respond("deny")] },
  "a question answered": { answers: [called("ask_user", question), said("thanks")], reactions: [respond("answer", "a")] },
  "malformed arguments": { tools: true, answers: [called("files_write", "{"), said("sorry")] },
  "an unlisted tool": { tools: true, answers: [called("nothing_here", "{}"), said("sorry")] },
  "stopped at a card": { tools: true, answers: [called("files_write", "{}")], reactions: [{ when: { type: "request.opened" }, do: "interrupt" }] },
};

async function provider(answers) {
  const requests = [];
  const queue = [...answers];
  const server = createServer((request, response) => {
    let body = "";
    request.on("data", (part) => { body += part; });
    request.on("end", () => {
      if (request.method !== "POST") {
        response.writeHead(200, { "content-type": "application/json" }).end('{"data":[]}');
        return;
      }
      requests.push({ path: request.url, authorization: request.headers.authorization, body: JSON.parse(body) });
      const answer = queue.shift() ?? refused(500, "no more answers");
      response.writeHead(answer.status, { "content-type": answer.type }).end(answer.body);
    });
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  return { url: `http://127.0.0.1:${server.address().port}/v1`, requests, close: () => new Promise((resolve) => server.close(resolve)) };
}

async function play(side, engine, scenario, key) {
  const root = realpathSync(mkdtempSync(join(tmpdir(), `omb-api-${side}-`)));
  mkdirSync(join(root, "home"));
  const mark = join(root, "calls");
  const toolServer = join(root, "tools.mjs");
  writeFileSync(toolServer, TOOL_SERVER);
  const fake = await provider(scenario.answers);
  const env = {
    PATH: [dirname(process.execPath), "/usr/bin", "/bin"].join(":"),
    HOME: join(root, "home"),
    OMB_DATA_DIR: join(root, "home"),
    NODE_ENV: "production",
    ...(scenario.retryScale ? { FAKE_OPENAI_COMPAT_RETRY_SCALE: "0", FAKE_GROK_RETRY_SCALE: "0" } : {}),
    ...(process.env.OMB_VERIFY_UPSTREAM_SOURCE ? { OMB_VERIFY_UPSTREAM_SOURCE: process.env.OMB_VERIFY_UPSTREAM_SOURCE } : {}),
  };
  const input = {
    engine,
    instanceId: "api-test",
    environment: { [KEY_ENV[engine]]: key },
    config: { url: fake.url, ...(engine === "modelgo" || engine === "openai-compat" ? { model: "fake-model" } : {}) },
    reactions: scenario.reactions,
    turn: {
      threadId: "t1", text: "hello", approvalMode: "ask", system: "You are a test bot.",
      transcript: [{ role: "user", text: "earlier" }, { role: "assistant", text: "answer" }],
      ...(scenario.tools ? { integrations: { custom: { files: { command: process.execPath, args: [toolServer], env: { MARK: mark } } } } } : {}),
    },
  };
  const file = join(root, "scenario.json");
  writeFileSync(file, JSON.stringify(input));
  const [command, args] = side === "node" ? [process.execPath, [nodeHarness, file]] : [rustDriver, [file]];
  const { stdout } = await run(command, args, { env, maxBuffer: 64 * 1024 * 1024, timeout: 60_000 });
  await fake.close();
  const result = { ...JSON.parse(stdout), requests: fake.requests, ran: existsSync(mark) };
  rmSync(root, { recursive: true, force: true });
  return result;
}

function view(result) {
  const requests = new Map();
  const events = (result.events ?? []).map((original) => {
    const event = { ...original };
    for (const key of ["eventId", "createdAt", "turnId", "providerInstanceId"]) delete event[key];
    if (event.requestId) {
      if (!requests.has(event.requestId)) requests.set(event.requestId, `<request-${requests.size + 1}>`);
      event.requestId = requests.get(event.requestId);
    }
    if (event.type === "turn.retrying") delete event.delayMs;
    return event;
  });
  return { events, responses: (result.responses ?? []).map((response) => response.outcome), error: result.error, ran: result.ran, requests: result.requests };
}

for (const engine of ENGINES) {
  for (const [name, scenario] of Object.entries(SCENARIOS)) {
    test(`${engine}: ${name}`, async () => {
      const key = `fake-${randomUUID()}`;
      const node = view(await play("node", engine, scenario, key));
      const rust = view(await play("rust", engine, scenario, key));
      assert.deepEqual(rust, node);
    });
  }
}
