// Loaded with --import into an isolated verification fixture of pinned Node: an https request to a host named in
// OMB_TEST_INTEGRATIONS_REDIRECT goes, over plain http, to the stand-in on this computer given for it.
// Every other address is left alone, and the fixture's bench-launch-block.cjs still refuses it.
// Each redirected request is written, without its headers or body, to <data dir>/integrations-redirect.jsonl.
//
// Security invariant: this loads only in a fixture whose temporary folder is inside its own data folder and that runs
// with OMB_VERIFY_LOOPBACK_ONLY=1, and every stand-in is http on 127.0.0.1 with a port.
import dns from "node:dns";
import dnsPromises from "node:dns/promises";
import { appendFileSync } from "node:fs";
import http from "node:http";
import https from "node:https";
import { syncBuiltinESMExports } from "node:module";
import { join } from "node:path";

const dataDir = process.env.OMB_DATA_DIR;
const raw = process.env.OMB_TEST_INTEGRATIONS_REDIRECT;
if (!dataDir || !raw || process.env.TMPDIR !== join(dataDir, "tmp") || process.env.OMB_VERIFY_LOOPBACK_ONLY !== "1") {
  throw new Error("Integration redirects require an isolated verification fixture");
}

const STAND_IN = /^http:\/\/127\.0\.0\.1:[1-9]\d{0,4}$/;
const HOST = /^(?:\*\.)?[a-z0-9-]+(?:\.[a-z0-9-]+)+$/;
const exact = new Map();
const suffixes = [];
for (const [host, origin] of Object.entries(JSON.parse(raw))) {
  if (!HOST.test(host) || typeof origin !== "string" || !STAND_IN.test(origin)) throw new Error(`Refused integration redirect for ${host}`);
  if (host.startsWith("*.")) suffixes.push([host.slice(1), origin]);
  else exact.set(host, origin);
}

function standIn(hostname) {
  const host = String(hostname ?? "").toLowerCase().replace(/\.$/, "");
  return exact.get(host) ?? suffixes.find(([suffix]) => host.endsWith(suffix))?.[1];
}

const log = join(dataDir, "integrations-redirect.jsonl");
const note = (via, method, url) => appendFileSync(log, `${JSON.stringify({ via, method: method.toUpperCase(), host: url.hostname, path: url.pathname + url.search })}\n`);

const originalFetch = globalThis.fetch;
globalThis.fetch = function fetch(input, init) {
  const isRequest = input instanceof Request;
  let url;
  try {
    url = new URL(isRequest ? input.url : input instanceof URL ? input.href : String(input));
  } catch {
    return originalFetch(input, init);
  }
  const origin = url.protocol === "https:" ? standIn(url.hostname) : undefined;
  if (!origin) return originalFetch(input, init);
  const moved = `${origin}${url.pathname}${url.search}`;
  note("fetch", init?.method ?? (isRequest ? input.method : "GET"), url);
  if (!isRequest) return originalFetch(moved, init);
  // undici 7 (Node 24) refuses a stream body in a RequestInit without duplex: "half".
  const copy = new Request(moved, { method: input.method, headers: input.headers, body: input.body, duplex: "half", redirect: input.redirect, signal: input.signal });
  return originalFetch(copy, init);
};

const requestArguments = (args) => {
  if (typeof args[0] === "string" || args[0] instanceof URL) {
    const url = new URL(args[0]);
    return typeof args[1] === "function" ? { url, options: {}, callback: args[1] } : { url, options: args[1] ?? {}, callback: args[2] };
  }
  const options = args[0] ?? {};
  const host = options.hostname ?? String(options.host ?? "localhost").replace(/:\d+$/, "");
  return { url: new URL(`https://${host}${options.path ?? "/"}`), options, callback: args[1] };
};

function redirected(args) {
  const { url, options, callback } = requestArguments(args);
  const origin = standIn(url.hostname);
  if (!origin) return null;
  const to = new URL(origin);
  const { lookup: _lookup, agent: _agent, ca: _ca, cert: _cert, key: _key, servername: _servername, rejectUnauthorized: _rejectUnauthorized, checkServerIdentity: _checkServerIdentity, host: _host, hostname: _hostname, port: _port, protocol: _protocol, path: _path, ...rest } = options;
  note("https", options.method ?? "GET", url);
  return http.request({ ...rest, protocol: "http:", hostname: to.hostname, port: Number(to.port), path: `${url.pathname}${url.search}`, agent: false }, callback);
}

const httpsRequest = https.request;
const httpsGet = https.get;
https.request = function request(...args) {
  return redirected(args) ?? httpsRequest.apply(this, args);
};
https.get = function get(...args) {
  const outgoing = redirected(args);
  if (!outgoing) return httpsGet.apply(this, args);
  outgoing.end();
  return outgoing;
};

// Pinned Node's public fetch (iCloud CalDAV) resolves a name and refuses any address that is not public before it calls
// https.request; a redirected host resolves to an address that is never connected to, so no real lookup is made.
const UNUSED_PUBLIC = { address: "17.253.144.10", family: 4 };
const lookupPromise = dnsPromises.lookup;
const promised = function lookup(hostname, options) {
  if (!standIn(hostname)) return lookupPromise.call(this, hostname, options);
  return Promise.resolve(options?.all ? [UNUSED_PUBLIC] : UNUSED_PUBLIC);
};
dnsPromises.lookup = promised;
if (dns.promises !== dnsPromises) dns.promises.lookup = promised;
const lookupCallback = dns.lookup;
dns.lookup = function lookup(hostname, options, callback) {
  const done = typeof options === "function" ? options : callback;
  const wanted = typeof options === "object" && options !== null ? options : {};
  if (!standIn(hostname)) return lookupCallback.call(this, hostname, options, callback);
  process.nextTick(() => (wanted.all ? done(null, [UNUSED_PUBLIC]) : done(null, UNUSED_PUBLIC.address, UNUSED_PUBLIC.family)));
};

// Named imports of node: built-ins keep the exports they had until this is called (Node 24 module.syncBuiltinESMExports).
syncBuiltinESMExports();
