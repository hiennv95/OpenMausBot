// Stand-ins for the outside services the integrations call (Netlify, Google, GitHub, X, iCloud, Postiz, MCP sign-in
// servers), pinned Node started with its https calls to those hosts sent to them, and the Rust server's matching
// environment. A request either server sent is compared with fake tokens replaced, so no token reaches a test's log.
import assert from "node:assert/strict";
import childProcess from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { syncBuiltinESMExports } from "node:module";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { launchVerificationServer } from "../../../../verification/upstream-source.mjs";

const PRELOAD = new URL("./integrations-redirect.mjs", import.meta.url);
const MAP_FILE = "integrations-redirect.json";
export const REDIRECT_ENV = "OMB_TEST_INTEGRATIONS_REDIRECT";
const STAND_IN = /^http:\/\/127\.0\.0\.1:[1-9]\d{0,4}$/;
const BODY_MAX = 8 * 1024 * 1024;

/** The names only a `contract-fixture` build reads. A release build must not carry any of them. */
export const FIXTURE_ONLY_NAMES = [REDIRECT_ENV, "OMB_TEST_GITHUB_API"];

/** The release build under test: `OMB_RUST_BIN`, else the release target. */
export const releaseBinary = () => process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));

export const carries = (path, name) => readFileSync(path).includes(Buffer.from(name));

/**
 * The `contract-fixture` build a stand-in test runs the Rust server from: `cargo build --release --features
 * contract-fixture`, named in OMB_RUST_FIXTURE_BIN. A release build ignores every stand-in and would send the test's
 * requests to the real services, so a binary that lacks the `names` the test relies on stops the test here.
 */
export function fixtureBinary(...names) {
  const path = process.env.OMB_RUST_FIXTURE_BIN;
  assert.ok(path, "OMB_RUST_FIXTURE_BIN must name a build made with --features contract-fixture: a release build ignores stand-ins and would reach the real services");
  for (const name of names.length ? names : [REDIRECT_ENV]) {
    assert.ok(carries(path, name), `${path} is not a contract-fixture build: it does not read ${name}`);
  }
  return path;
}

/** What a provider says when it refuses a token it knows (403) or one that has run out (401). */
export const REFUSALS = {
  forbidden: { status: 403, headers: { "content-type": "application/json" }, body: { error: "forbidden", message: "Resource not accessible by this token" } },
  expired: {
    status: 401,
    headers: { "content-type": "application/json", "www-authenticate": 'Bearer error="invalid_token", error_description="The access token expired"' },
    body: { error: "invalid_token", error_description: "The access token expired" },
  },
};

function written(response, answer = {}) {
  const headers = { ...answer.headers };
  let body = answer.body ?? "";
  if (typeof body !== "string" && !Buffer.isBuffer(body)) {
    body = JSON.stringify(body);
    headers["content-type"] ??= "application/json";
  }
  response.writeHead(answer.status ?? 200, headers);
  response.end(body);
}

/**
 * A stand-in service on 127.0.0.1. `handlers` maps "METHOD /path" (or "METHOD /path?query", tried first) to a function
 * of the recorded request, or to a fixed answer, `{ status, headers, body }`; a body that is not a string or Buffer is
 * sent as JSON. `refusals` replaces REFUSALS for this service. A request no handler names is answered 404 and recorded.
 */
export async function fakeService(handlers = {}, { refusals = {} } = {}) {
  const requests = [];
  const sockets = new Set();
  let current = "ok";
  const answers = { ...REFUSALS, ...refusals };
  const server = createServer(async (request, response) => {
    const chunks = [];
    let size = 0;
    for await (const chunk of request) {
      size += chunk.length;
      if (size > BODY_MAX) return void request.socket.destroy();
      chunks.push(chunk);
    }
    const url = new URL(request.url, "http://stand-in");
    const recorded = { method: request.method, path: url.pathname + url.search, headers: { ...request.headers }, body: Buffer.concat(chunks).toString("utf8") };
    requests.push(recorded);
    if (current !== "ok") return written(response, answers[current]);
    const handler = handlers[`${request.method} ${recorded.path}`] ?? handlers[`${request.method} ${url.pathname}`];
    if (!handler) return written(response, { status: 404, body: { error: "not_found" } });
    try {
      written(response, typeof handler === "function" ? await handler(recorded) : handler);
    } catch (error) {
      written(response, { status: 500, body: { error: "stand-in handler failed", message: String(error?.message ?? error) } });
    }
  });
  server.on("connection", (socket) => {
    if (current === "offline") return void socket.resetAndDestroy();
    sockets.add(socket);
    socket.on("close", () => sockets.delete(socket));
  });
  server.listen(0, "127.0.0.1");
  await new Promise((resolve, reject) => {
    server.once("listening", resolve);
    server.once("error", reject);
  });
  const url = `http://127.0.0.1:${server.address().port}`;
  return {
    url,
    requests,
    /** "ok", "offline" (every connection, open or new, is reset; the port stays held), "forbidden" or "expired". */
    mode(next) {
      if (!["ok", "offline", "forbidden", "expired"].includes(next)) throw new Error(`unknown stand-in mode ${next}`);
      current = next;
      if (next === "offline") for (const socket of sockets) socket.resetAndDestroy();
    },
    async close() {
      for (const socket of sockets) socket.destroy();
      await new Promise((resolve) => server.close(resolve));
    },
  };
}

/** `{ host: standInUrl }` checked as the preload and the Rust server check it; "*.example.com" names every subdomain. */
export function redirectMap(redirects) {
  const map = {};
  for (const [host, target] of Object.entries(redirects)) {
    const origin = typeof target === "string" ? target : target?.url;
    if (!/^(?:\*\.)?[a-z0-9-]+(?:\.[a-z0-9-]+)+$/.test(host) || !STAND_IN.test(origin ?? "")) throw new Error(`refused redirect for ${host}`);
    map[host] = origin;
  }
  return map;
}

let intercepting = false;

// launchVerificationServer passes the fixture no NODE_OPTIONS and no --import of a caller's choosing, so its spawn is
// wrapped: only a spawn of this Node running a server/index.ts, for a loopback-only fixture whose data folder holds the
// redirect map, gains the preload.
function interceptFixtureSpawn() {
  if (intercepting) return;
  intercepting = true;
  const spawn = childProcess.spawn;
  childProcess.spawn = function (command, args, options) {
    const env = options?.env;
    const script = Array.isArray(args) ? args.at(-1) : undefined;
    const mapFile = env?.OMB_DATA_DIR ? join(env.OMB_DATA_DIR, MAP_FILE) : undefined;
    if (command !== process.execPath || !env || !/[\\/]server[\\/]index\.ts$/.test(script ?? "") || env.OMB_VERIFY_LOOPBACK_ONLY !== "1" || !existsSync(mapFile)) {
      return spawn.call(this, command, args, options);
    }
    const map = JSON.stringify(redirectMap(JSON.parse(readFileSync(mapFile, "utf8"))));
    return spawn.call(this, command, [...args.slice(0, -1), "--import", PRELOAD.href, script], { ...options, env: { ...env, [REDIRECT_ENV]: map } });
  };
  syncBuiltinESMExports();
}

/**
 * Pinned Node's verification fixture with its https calls to each host in `redirects` sent to its stand-in. `env` and
 * `options.configure` / `options.extraProviders` are launchVerificationServer's. Returns its server; `redirected()`
 * reads what the preload sent where, without headers or bodies.
 */
export async function launchRedirectedNode(redirects, env = {}, { configure, extraProviders = [] } = {}) {
  const map = redirectMap(redirects);
  interceptFixtureSpawn();
  const node = await launchVerificationServer(env, undefined, undefined, undefined, undefined, undefined, extraProviders, undefined, undefined, (config, dataDir) => {
    writeFileSync(join(dataDir, MAP_FILE), JSON.stringify(map));
    configure?.(config, dataDir);
  });
  const log = join(node.info.dataDir, "integrations-redirect.jsonl");
  node.redirected = () => (existsSync(log) ? readFileSync(log, "utf8").trim().split("\n").filter(Boolean).map((line) => JSON.parse(line)) : []);
  return node;
}

/** The Rust server's environment for the same stand-ins: the same map, under the same name. */
export function rustRedirectEnv(redirects) {
  return { [REDIRECT_ENV]: JSON.stringify(redirectMap(redirects)) };
}

/** A token no real provider issued; its shape is what `redactor` finds even when a test forgets to name it. */
export function fakeToken(kind = "token") {
  return `omb_fake_${kind.replace(/[^a-z0-9]/gi, "")}_${randomBytes(12).toString("hex")}`;
}

const FAKE_TOKEN = /omb_fake_[A-Za-z0-9]+_[0-9a-f]{24}/g;
const SECRET_HEADERS = new Set(["authorization", "proxy-authorization", "cookie", "set-cookie", "x-api-key", "api-key", "private-token"]);
const SECRET_FIELDS = /^(?:access_token|refresh_token|id_token|client_secret|code|code_verifier|password|token|secret|api_key|apikey|assertion)$/i;

/**
 * Replaces each secret (as written, URL-encoded and base64) and every fakeToken with a placeholder named by the order
 * it first appears, so the same token sent by both servers reads the same and a different one does not.
 */
export function redactor(secrets = []) {
  const names = new Map();
  const nameOf = (value) => {
    if (!names.has(value)) names.set(value, `<secret${names.size}>`);
    return names.get(value);
  };
  const forms = secrets.filter(Boolean).flatMap((secret) => [secret, encodeURIComponent(secret), Buffer.from(secret).toString("base64")].map((form) => [form, secret]));
  forms.sort((a, b) => b[0].length - a[0].length);
  const text = (value) => {
    let out = String(value);
    for (const [form, secret] of forms) out = out.split(form).join(nameOf(secret));
    return out.replace(FAKE_TOKEN, (token) => nameOf(token));
  };
  const unnamed = (value) => {
    const cleaned = text(value);
    if (cleaned !== String(value)) return cleaned;
    return `<unknown:${createHash("sha256").update(String(value)).digest("hex").slice(0, 8)}>`;
  };
  return { text, unnamed };
}

function bodyShape(body, type, redact) {
  if (!body) return body;
  if (/json/.test(type)) {
    try {
      const walk = (value, key) => {
        if (Array.isArray(value)) return value.map((item) => walk(item));
        if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, walk(v, k)]));
        if (typeof value === "string") return key && SECRET_FIELDS.test(key) ? redact.unnamed(value) : redact.text(value);
        return value;
      };
      return { json: walk(JSON.parse(body)) };
    } catch {}
  }
  if (/x-www-form-urlencoded/.test(type)) {
    return { form: [...new URLSearchParams(body)].map(([k, v]) => [k, SECRET_FIELDS.test(k) ? redact.unnamed(v) : redact.text(v)]) };
  }
  return { text: redact.text(body) };
}

/**
 * One recorded request with only what both servers must agree on: its method, its path (query included), the headers
 * named in `headers` (default authorization, content-type, accept and every x- header) and its body, parsed when it is
 * JSON or a form. Every secret is replaced as `redactor` does; a sensitive header or field holding a value not named
 * reads as a hash prefix.
 */
export function sanitizedRequest(request, { redact = redactor(), headers = ["authorization", "content-type", "accept"], allX = true } = {}) {
  const kept = {};
  for (const [name, value] of Object.entries(request.headers ?? {})) {
    const key = name.toLowerCase();
    if (!headers.includes(key) && !(allX && key.startsWith("x-"))) continue;
    if (!SECRET_HEADERS.has(key)) kept[key] = redact.text(value);
    else {
      const [scheme, ...rest] = String(value).split(" ");
      kept[key] = rest.length ? `${scheme} ${redact.unnamed(rest.join(" "))}` : redact.unnamed(value);
    }
  }
  const url = new URL(request.path, "http://stand-in");
  const query = [...url.searchParams].map(([k, v]) => `${k}=${SECRET_FIELDS.test(k) ? redact.unnamed(v) : redact.text(v)}`).join("&");
  return {
    method: request.method,
    path: redact.text(url.pathname) + (query ? `?${query}` : ""),
    headers: kept,
    body: bodyShape(request.body, String(request.headers?.["content-type"] ?? ""), redact),
  };
}

/**
 * Asserts that the Rust server sent the stand-in what pinned Node sent, request by request, in order. `secrets` are the
 * fake tokens the test handed out; the failure message and diff carry only placeholders. `normalize` may rewrite each
 * sanitized request (ids, clock readings) before the comparison.
 */
export function assertSameRequests(label, nodeRequests, rustRequests, { secrets = [], headers, allX, normalize = (request) => request } = {}) {
  const redact = redactor(secrets);
  const shape = (list) => list.map((request) => normalize(sanitizedRequest(request, { redact, headers, allX })));
  const node = shape(nodeRequests);
  const rust = shape(rustRequests);
  assert.deepEqual(rust, node, `${label}: the requests the Rust server sent differ from pinned Node's`);
}

/** Asserts that `text` (an answer, a log, a file) holds none of `secrets`, without printing them. */
export function assertNoSecrets(label, text, secrets) {
  const redact = redactor(secrets);
  const found = secrets.map((secret, at) => (String(text).includes(secret) ? `secret #${at}` : null)).filter(Boolean);
  FAKE_TOKEN.lastIndex = 0;
  if (FAKE_TOKEN.test(String(text))) found.push("a fake token");
  assert.deepEqual(found, [], `${label}: ${redact.text(String(text).slice(0, 400))}`);
}
