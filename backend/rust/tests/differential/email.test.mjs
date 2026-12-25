// Gives pinned Node and the Rust server the same mailbox requests on copies of one seeded workspace and compares every
// answer and the mailboxes each saves (email.json.enc, opened with email-key). Every mail server named is on this
// computer: a closed port, or the shared fake service, which speaks HTTP and never mail. Nothing here reaches a real
// mail host, DNS name or provider; no request leaves the mail host unset, which would start a lookup in Node. The
// Rust-only discovery test at the end sends the autoconfig requests Rust makes to a stand-in and reads what a mail
// server on this computer hears.
import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createCipheriv, createDecipheriv, createHash, randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { copyFileSync, existsSync, readFileSync, writeFileSync } from "node:fs";
import { mkdtemp, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createServer as createTcpServer } from "node:net";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { copyVerificationWorkspace, launchVerificationServer, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";
import { pair } from "./cloud-send-callers.mjs";
import { REDIRECT_ENV, assertNoSecrets, fakeService, fixtureBinary, rustRedirectEnv } from "./integrations-rig.mjs";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
const run = promisify(execFile);
const FILES = ["email.json.enc", "email-key"];
const KEY = randomBytes(32).toString("hex");

const seal = (text) => {
  const nonce = randomBytes(12);
  const cipher = createCipheriv("aes-256-gcm", createHash("sha256").update(KEY).digest(), nonce);
  const body = Buffer.concat([cipher.update(text, "utf8"), cipher.final()]);
  return Buffer.concat([nonce, body, cipher.getAuthTag()]);
};

const opened = (dir) => {
  const file = join(dir, "email.json.enc");
  if (!existsSync(file)) return null;
  const key = readFileSync(join(dir, "email-key"), "utf8").trim();
  const data = readFileSync(file);
  const decipher = createDecipheriv("aes-256-gcm", createHash("sha256").update(key).digest(), data.subarray(0, 12));
  decipher.setAuthTag(data.subarray(data.length - 16));
  return Buffer.concat([decipher.update(data.subarray(12, data.length - 16)), decipher.final()]).toString("utf8");
};

async function seeded(t, accounts) {
  const root = await mkdtemp(join(tmpdir(), "omb-email-"));
  t.after(() => removeTempDir(root));
  await run(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, "seed-search", randomUUID()], {
    env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 30_000,
  });
  await writeFile(join(root, "environment-id"), randomUUID());
  if (accounts) {
    writeFileSync(join(root, "email-key"), `${KEY}\n`, { mode: 0o600 });
    writeFileSync(join(root, "email.json.enc"), seal(JSON.stringify({ version: 1, accounts })), { mode: 0o600 });
  }
  return root;
}

async function startRust(t, root, owner, { bin = binary, env = {} } = {}) {
  const child = spawn(bin, [], { stdio: ["pipe", "pipe", "inherit"], env: { ...env, OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1" } });
  t.after(() => waitForExit(child, { signal: "SIGTERM" }));
  const stdout = createInterface({ input: child.stdout });
  t.after(() => stdout.close());
  const [line] = await once(stdout, "line", { signal: AbortSignal.timeout(10_000) });
  const rust = { url: line.split(" ").at(-1), dir: root, child };
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  const headers = { "sec-fetch-site": "same-origin", [ownerHeader]: owner };
  await waitFor(async () => (await fetch(`${rust.url}/api/auth/session`, { headers: { ...headers, origin: rust.url } })).status === 200, 3_000);
  return rust;
}

async function servers(t, root) {
  const owner = randomBytes(32).toString("base64url");
  let nodeDir;
  const node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0" },
    undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (_config, copy) => {
      nodeDir = copy;
      copyVerificationWorkspace(root, copy);
      for (const name of FILES) if (existsSync(join(root, name))) copyFileSync(join(root, name), join(copy, name));
    });
  t.after(() => node.close());
  const rust = await startRust(t, root, owner);
  return { owner, node: { url: node.info.url, dir: nodeDir }, rust };
}

/** `type`: the content-type to send, or null for none; a JSON body gets application/json unless it says otherwise. */
async function ask(server, owner, method, path, body, { raw, type, bearer } = {}) {
  const headers = { "sec-fetch-site": "same-origin", origin: server.url, ...(bearer ? { authorization: `Bearer ${bearer}` } : { [ownerHeader]: owner }) };
  const init = { method, headers, signal: AbortSignal.timeout(30_000) };
  if (body !== undefined || raw !== undefined) {
    init.body = raw ?? JSON.stringify(body);
    if (type !== null) headers["content-type"] = type ?? "application/json";
  } else if (type) headers["content-type"] = type;
  const response = await fetch(server.url + path, init);
  return { status: response.status, text: await response.text() };
}

async function compare(label, both, steps) {
  for (const [method, path, body, options] of steps) {
    const answers = {};
    for (const side of ["node", "rust"]) answers[side] = await ask(both[side], both.owner, method, path, body, options);
    assert.deepEqual(answers.rust, answers.node, `${label}: ${method} ${path} ${JSON.stringify(body) ?? options?.raw ?? ""}`);
    assert.equal(opened(both.rust.dir), opened(both.node.dir), `${label}: mailboxes saved after ${method} ${path}`);
    for (const side of ["node", "rust"]) assert.ok(!answers[side].text.includes("fake-pass"), `${label}: no password in ${side}'s answer`);
  }
}

/** A port on this computer where nothing listens. */
async function closedPort() {
  const service = await fakeService({});
  const port = Number(new URL(service.url).port);
  await service.close();
  return port;
}

test("mailbox routes refuse, validate and fail to reach a closed mail server alike, and save nothing", { skip: process.platform === "win32", timeout: 240_000 }, async (t) => {
  const port = await closedPort();
  const root = await seeded(t);
  const both = await servers(t, root);
  const long = "x".repeat(21_000);
  await compare("routes", both, [
    ["GET", "/api/email"],
    ["PUT", "/api/email", {}],
    ["GET", "/api/email/accounts"],
    ["POST", "/api/email/accounts", { address: "ann@shop.example", password: "fake-pass" }, { type: "text/plain" }],
    ["POST", "/api/email/accounts", undefined, { raw: "{not json" }],
    ["POST", "/api/email/accounts", undefined, { raw: JSON.stringify({ address: "ann@shop.example", password: long }) }],
    ["POST", "/api/email/accounts", undefined, { raw: "" , type: "application/json; charset=utf-8" }],
    ["POST", "/api/email/accounts", { address: "ann@shop.example" }],
    ["POST", "/api/email/accounts", { address: "ann@shop.example", password: "fake-pass", other: 1 }],
    ["POST", "/api/email/accounts", { address: "ann@shop.example", password: "fake-pass", imapPort: 70_000 }],
    ["POST", "/api/email/accounts", { address: "ann@shop.example", password: "fake-pass", smtpSecurity: "ssl" }],
    ["POST", "/api/email/accounts", { address: "ann@shop", password: "fake-pass", imapHost: "127.0.0.1", smtpHost: "127.0.0.1" }],
    ["POST", "/api/email/accounts", { address: " a n@shop.example ", password: "fake-pass", imapHost: "127.0.0.1", smtpHost: "127.0.0.1" }],
    ["POST", "/api/email/accounts", { address: "ann@shop.example", password: "fake-pass", imapHost: "mail_shop.example", smtpHost: "127.0.0.1" }],
    ["POST", "/api/email/accounts", { address: "ann@shop.example", password: "fake-pass", imapHost: "127.0.0.1", smtpHost: "smtp shop" }],
    ["POST", "/api/email/accounts", { address: "ann@shop.example", password: "fake-pass", imapHost: "127.0.0.1", imapPort: port, smtpHost: "127.0.0.1", smtpPort: port }],
    ["POST", "/api/email/accounts", { address: "ann@shop.example", password: "fake-pass", imapHost: " 127.0.0.1 ", imapPort: port, smtpHost: "127.0.0.1", smtpSecurity: "tls", smtpPort: port }],
    ["DELETE", "/api/email/accounts/ann%40shop.example"],
    ["DELETE", "/api/email/accounts/ab"],
    ["DELETE", "/api/email/accounts/%E0%A4%A"],
    ["GET", "/api/email/accounts/ann%40shop.example"],
    ["POST", "/api/email/accounts/ann%40shop.example/test", undefined, { type: "application/json" }],
    ["POST", "/api/email/accounts/ann%40shop.example/test", undefined, { raw: "{not json" }],
    ["POST", "/api/email/accounts/ann%40shop.example/test", undefined, { type: null, raw: "x" }],
    ["POST", "/api/email/accounts/ann%40shop.example/outgoing", { smtpHost: "127.0.0.1", password: "x" }],
    ["POST", "/api/email/accounts/ann%40shop.example/outgoing", { smtpHost: "127.0.0.1" }],
    ["POST", "/api/email/accounts/ann%40shop.example/other", {}],
    ["GET", "/api/email"],
  ]);
});

test("saved mailboxes show, check their outgoing server, send a test and disconnect alike, in answers and on disk", { skip: process.platform === "win32", timeout: 240_000 }, async (t) => {
  const closed = await closedPort();
  const http = await fakeService({});
  t.after(() => http.close());
  const speaks = Number(new URL(http.url).port);
  const at = 1_700_000_000_000;
  const imap = { host: "127.0.0.1", port: closed, secure: true };
  const root = await seeded(t, [
    { address: "read@shop.example", username: "read@shop.example", password: "fake-pass-r", imap, connectedAt: at, problem: "Reading works. No sending." },
    { address: "send@shop.example", username: "send", password: "fake-pass-s", imap, smtp: { host: "127.0.0.1", port: closed, secure: false }, connectedAt: at },
    { address: "tls@shop.example", username: "tls", password: "fake-pass-t", imap, smtp: { host: "127.0.0.1", port: speaks, secure: true }, smtpUsername: "tls-out", smtpPassword: "fake-pass-o", connectedAt: at + 1 },
    { address: "held@shop.example", username: "held", password: "fake-pass-h", imap, smtp: { host: "127.0.0.1", port: closed, secure: true }, sendingProblem: "The outgoing server 127.0.0.1:1 refused the password.", connectedAt: at + 2 },
  ]);
  const both = await servers(t, root);
  await compare("saved", both, [
    ["GET", "/api/email"],
    ["POST", "/api/email/accounts/read%40shop.example/test", undefined, { type: "application/json" }],
    ["POST", "/api/email/accounts/held%40shop.example/test", undefined, { type: "application/json" }],
    ["POST", "/api/email/accounts/send%40shop.example/test", undefined, { type: "application/json" }],
    ["POST", "/api/email/accounts/TLS%40shop.example/test", undefined, { type: "application/json" }],
    ["GET", "/api/email"],
    ["POST", "/api/email/accounts/read%40shop.example/outgoing", { smtpHost: "mail_shop.example" }],
    ["POST", "/api/email/accounts/read%40shop.example/outgoing", { smtpHost: "127.0.0.1", smtpPort: closed, smtpSecurity: "starttls", smtpUsername: " other " }],
    ["POST", "/api/email/accounts/send%40shop.example/outgoing", { smtpHost: "127.0.0.1", smtpPort: closed, smtpSecurity: "tls" }],
    ["POST", "/api/email/accounts/held%40shop.example/outgoing", { smtpHost: "127.0.0.1", smtpPort: closed }],
    ["POST", "/api/email/accounts/send%40shop.example/outgoing", { smtpHost: "127.0.0.1", smtpPort: speaks, smtpSecurity: "tls", smtpPassword: "fake-pass-n" }],
    ["GET", "/api/email"],
    ["DELETE", "/api/email/accounts/READ%40shop.example"],
    ["DELETE", "/api/email/accounts/send%40shop.example"],
    ["DELETE", "/api/email/accounts/tls%40shop.example"],
    ["DELETE", "/api/email/accounts/held%40shop.example"],
    ["DELETE", "/api/email/accounts/held%40shop.example"],
  ]);
  assert.equal(existsSync(join(both.rust.dir, "email.json.enc")), false);
  assert.equal(readFileSync(join(both.rust.dir, "email-key"), "utf8"), `${KEY}\n`);
  for (const request of http.requests) assert.ok(!JSON.stringify(request).includes("fake-pass"), "no password reached the fake service");
});

test("a mailbox file this backend can't open is no mailboxes, as in Node", { skip: process.platform === "win32", timeout: 120_000 }, async (t) => {
  const root = await seeded(t);
  writeFileSync(join(root, "email-key"), `${KEY}\n`, { mode: 0o600 });
  writeFileSync(join(root, "email.json.enc"), randomBytes(64), { mode: 0o600 });
  const both = await servers(t, root);
  for (const side of ["node", "rust"]) {
    assert.deepEqual(await ask(both[side], both.owner, "GET", "/api/email"), { status: 200, text: JSON.stringify({ state: "signed-out", accounts: [] }) });
  }
});

/** Each step asked of both servers with that side's paired device; the answers and the mailboxes saved must match. */
async function compareDevice(label, both, tokens, steps) {
  for (const [method, path, body, options] of steps) {
    const answers = {};
    for (const side of ["node", "rust"]) answers[side] = await ask(both[side], both.owner, method, path, body, { ...options, bearer: tokens[side] });
    assert.deepEqual(answers.rust, answers.node, `${label}: ${method} ${path}`);
    assert.equal(opened(both.rust.dir), opened(both.node.dir), `${label}: mailboxes saved after ${method} ${path}`);
    both.lastDevice = answers.rust;
  }
}

test("a paired device is refused the mailboxes unless it has the admin scope, as in Node", { skip: process.platform === "win32", timeout: 240_000 }, async (t) => {
  const root = await seeded(t, [
    { address: "read@shop.example", username: "read@shop.example", password: "fake-pass-r", imap: { host: "127.0.0.1", port: await closedPort(), secure: true }, connectedAt: 1_700_000_000_000 },
  ]);
  const both = await servers(t, root);
  const phone = { node: (await pair(both.node, both.owner, ["client"])).token, rust: (await pair(both.rust, both.owner, ["client"])).token };
  const admin = { node: (await pair(both.node, both.owner, ["admin", "client"])).token, rust: (await pair(both.rust, both.owner, ["admin", "client"])).token };
  const steps = [
    ["GET", "/api/email"],
    ["GET", "/api/email/accounts"],
    ["POST", "/api/email/accounts", { address: "ann@shop.example", password: "fake-pass-n", imapHost: "127.0.0.1", smtpHost: "127.0.0.1" }],
    ["POST", "/api/email/accounts/read%40shop.example/test", undefined, { type: "application/json" }],
    ["DELETE", "/api/email/accounts/read%40shop.example"],
  ];
  await compareDevice("client only", both, phone, steps);
  assert.equal(both.lastDevice.status, 403);
  for (const side of ["node", "rust"]) {
    const refused = await ask(both[side], both.owner, "GET", "/api/email", undefined, { bearer: phone[side] });
    assert.equal(refused.status, 403, `${side}: a device without admin is refused`);
    assert.ok(!refused.text.includes("shop.example"), `${side}: the refusal names no mailbox`);
  }
  assert.ok(opened(both.rust.dir).includes("read@shop.example"), "the refused delete left the mailbox");
  await compareDevice("admin", both, admin, [["GET", "/api/email"], ["POST", "/api/email/accounts/read%40shop.example/test", undefined, { type: "application/json" }]]);
  assert.equal(both.lastDevice.status, 200);
  await compareDevice("admin deletes", both, admin, [["DELETE", "/api/email/accounts/read%40shop.example"], ["GET", "/api/email"]]);
});

/** A mail server on this computer that speaks plain text and keeps what it is sent. */
async function plainMailServer(greeting, reply) {
  const heard = [];
  const server = createTcpServer((socket) => {
    socket.on("error", () => {});
    socket.write(greeting);
    socket.on("data", (chunk) => {
      heard.push(chunk.toString("latin1"));
      const answer = reply?.(chunk.toString("latin1"));
      if (answer) socket.write(answer);
    });
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  return { port: server.address().port, heard, close: () => new Promise((resolve) => { server.closeAllConnections?.(); server.close(resolve); }) };
}

const autoconfig = (blocks) => `<?xml version="1.0"?><clientConfig><emailProvider id="shop.invalid">${blocks}</emailProvider></clientConfig>`;
const incoming = (port, socket) => `<incomingServer type="imap"><hostname>127.0.0.1</hostname><port>${port}</port><socketType>${socket}</socketType><username>%EMAILADDRESS%</username></incomingServer>`;
const outgoing = (port, socket) => `<outgoingServer type="smtp"><hostname>127.0.0.1</hostname><port>${port}</port><socketType>${socket}</socketType><username>%EMAILADDRESS%</username></outgoingServer>`;

// Pinned Node also asks DNS for MX, SRV, CNAME and PTR records, which a test must not send, so this is Rust's own.
// shop.invalid never resolves (RFC 2606): the usual names guessed after the autoconfig files go nowhere.
test("a mailbox is looked for in the autoconfig files over https, and no password goes to a server that is not on TLS", { skip: process.platform === "win32", timeout: 240_000 }, async (t) => {
  const tlsPort = await plainMailServer("* OK plain imap\r\n");
  const startPort = await plainMailServer("* OK plain imap\r\n", (text) => (/CAPABILITY/i.test(text) ? `* CAPABILITY IMAP4rev1 AUTH=PLAIN\r\n${text.split(" ")[0]} OK done\r\n` : ""));
  const submission = await plainMailServer("220 plain smtp ESMTP\r\n", (text) => (/EHLO/i.test(text) ? "250-plain\r\n250 AUTH PLAIN LOGIN\r\n" : ""));
  t.after(() => Promise.all([tlsPort.close(), startPort.close(), submission.close()]));
  const config = autoconfig(`${incoming(tlsPort.port, "SSL")}${incoming(startPort.port, "STARTTLS")}${outgoing(submission.port, "STARTTLS")}`);
  const web = await fakeService({ "GET /mail/config-v1.1.xml": { status: 200, headers: { "content-type": "text/xml" }, body: config } });
  t.after(() => web.close());
  const redirects = { "autoconfig.shop.invalid": web.url, "shop.invalid": web.url, "autoconfig.thunderbird.net": web.url };
  const at = 1_700_000_000_000;
  const root = await seeded(t, [
    { address: "read@shop.invalid", username: "read@shop.invalid", password: "fake-pass-r", imap: { host: "127.0.0.1", port: tlsPort.port, secure: true }, connectedAt: at },
  ]);
  const owner = randomBytes(32).toString("base64url");
  const rust = await startRust(t, root, owner, { bin: fixtureBinary(REDIRECT_ENV), env: rustRedirectEnv(redirects) });
  const connect = await ask(rust, owner, "POST", "/api/email/accounts", { address: "ann@shop.invalid", password: "fake-pass-new" });
  assert.equal(connect.status, 200);
  assert.equal(JSON.parse(connect.text).ok, false);
  const outgoingCheck = await ask(rust, owner, "POST", "/api/email/accounts/read%40shop.invalid/outgoing", {});
  assert.equal(outgoingCheck.status, 200);
  const asked = web.requests.map((request) => `${request.method} ${request.path}`);
  for (const expected of ["GET /mail/config-v1.1.xml", "GET /.well-known/autoconfig/mail/config-v1.1.xml", "GET /v1.1/shop.invalid"]) {
    assert.ok(asked.includes(expected), `asked ${expected}: ${asked.join(", ")}`);
  }
  for (const request of web.requests) assert.equal(request.headers.accept, "text/xml,application/xml");
  assertNoSecrets("autoconfig requests", JSON.stringify(web.requests), ["fake-pass-new", "fake-pass-r"]);
  const heard = [...tlsPort.heard, ...startPort.heard, ...submission.heard].join("");
  assert.ok(startPort.heard.length > 0 && submission.heard.length > 0, "the plain servers were tried");
  assertNoSecrets("what the mail servers heard", heard, ["fake-pass-new", "fake-pass-r"]);
  assert.ok(!/\b(?:LOGIN|AUTHENTICATE|AUTH)\b/.test(startPort.heard.join("").replace(/CAPABILITY|STARTTLS/g, "")), "no sign-in on the plain IMAP port");
  assert.ok(!/AUTH\s/.test(submission.heard.join("")), "no AUTH on the plain SMTP port");
  assert.equal(opened(root).includes("fake-pass-new"), false, "nothing saved for the refused mailbox");
});
