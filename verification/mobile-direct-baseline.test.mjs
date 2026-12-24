import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { DatabaseSync } from "node:sqlite";
import { copyFileSync } from "node:fs";
import { access, mkdir, mkdtemp, readFile, rename, rmdir, symlink, unlink, writeFile } from "node:fs/promises";
import { createConnection } from "node:net";
import { createServer } from "node:http";
import { tmpdir, totalmem } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { isDeepStrictEqual, promisify } from "node:util";
import { http, json, waitFor } from "../companion/test/e2e/rig.ts";
import { copyVerificationWorkspace, importUpstream, launchVerificationServer, upstreamPath } from "./upstream-source.mjs";
import { removeTempDir, waitForExit } from "../server/testing/cleanup.ts";
import { freePortBlock } from "../server/testing/ports.ts";
import { openEvents, pairReferencePhone, replay } from "./fixtures/mobile-direct.mjs";

const [
  { credentialHash, keyId, psk },
  { TRANSPORT_DIRECT },
  { parseDescriptor },
  { dial },
  { SessionClosed },
] = await Promise.all([
  importUpstream("companion/src/e2e/credentials.ts"),
  importUpstream("companion/src/e2e/noise.ts"),
  importUpstream("companion/src/e2e/descriptor.ts"),
  importUpstream("companion/src/e2e/phone.ts"),
  importUpstream("companion/src/e2e/session.ts"),
]);

const snapshotPath = "/api/bots?messages=200&tail=20";

const binary = process.env.OMB_RUST_CONTRACT_BIN ?? fileURLToPath(
  new URL("../backend/rust/target/contract-fixture/release/omb-backend", import.meta.url),
);
const defaultBinary = process.env.OMB_RUST_BIN ?? fileURLToPath(
  new URL("../backend/rust/target/release/omb-backend", import.meta.url),
);
const seed = upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs");
const companionSeed = upstreamPath("backend/rust/tests/fixtures/companion-direct.mjs");

test("the Rust Companion rejects unsafe LAN configuration before serving", async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-lan-config-"));
  t.after(() => removeTempDir(root));
  await writeFile(join(root, "environment-id"), randomUUID());

  const directory = { OMB_CONTRACT_COMPANION_DIR: root };
  const desktop = { ...directory, OMB_DESKTOP_PARENT: "1", OMB_DATA_DIR: root };
  const privateAddress = "192.168.32.1:0";
  const invalidAddress = /requires a private or link-local IPv4 address and port/;
  const cases = [
    [privateAddress, {}, /requires OMB_CONTRACT_COMPANION_DIR/],
    [privateAddress, directory, /requires desktop authorization/],
    ...["0.0.0.0:0", "127.0.0.1:0", "192.0.2.4:0", "[::]:0"].map((value) =>
      [value, desktop, invalidAddress]),
  ];

  for (const [address, env, message] of cases) {
    await assert.rejects(promisify(execFile)(binary, [], {
      env: { ...env, OMB_CONTRACT_COMPANION_LAN: address },
      timeout: 5_000,
    }), (error) => {
      assert.equal(error.code, 1, address);
      assert.match(error.stderr, message);
      assert.equal(error.stdout, "");
      return true;
    });
  }
});

test("the reference phone pairs, sends, resumes and is revoked through Node Companion", {
  timeout: 30_000,
}, async (t) => {
  const answer = "Reply from the isolated Node engine";
  const upstream = await launchVerificationServer({
    FAKE_CLAUDE_MODE: "happy",
    FAKE_CLAUDE_TOOL_CALLS: "[]",
    FAKE_CLAUDE_REPLIES: JSON.stringify([answer]),
  }, t.signal);
  t.after(() => upstream.close());
  let unexpectedRequests = 0;
  const occupied = createServer((_request, response) => {
    unexpectedRequests++;
    response.writeHead(404).end();
  });
  occupied.listen(0, "127.0.0.1");
  await once(occupied, "listening");
  t.after(() => new Promise((resolve) => occupied.close(resolve)));
  const occupiedPort = occupied.address().port;
  let allocations = 0;
  const collisions = [occupiedPort - 1, occupiedPort];
  const fixture = await pairReferencePhone(t, upstream.info.url, undefined, {
    findPort: () => collisions[allocations++] ?? freePortBlock([0, 1]),
  });
  assert.equal(allocations, 3);
  assert.equal(unexpectedRequests, 0);
  const { token, device, plain, control, connect, restart } = fixture;
  const phone = await connect(token);
  const snapshot = await http(phone, "GET", snapshotPath, { token });
  assert.equal(snapshot.status, 200);
  const { bots, cursor } = json(snapshot);
  assert.match(cursor, /^[\w-]+:\d+$/);
  const bot = bots[0];
  assert.ok(bot?.id);
  const downgrade = await fetch(plain + snapshotPath, {
    headers: { authorization: `Bearer ${token}` }, signal: t.signal,
  });
  assert.equal(downgrade.status, 426);
  await downgrade.arrayBuffer();

  const text = "Reply over the direct Companion connection.";
  const send = await http(phone, "POST", `/api/bots/${bot.id}/messages`, {
    token, body: JSON.stringify({ text, sendId: randomUUID() }), headers: { "content-type": "application/json" },
  });
  assert.equal(send.status, 202, send.body.toString());
  const receipt = json(send);
  assert.equal(receipt.message.text, text);
  phone.shutdown();

  await restart();
  const reconnected = await connect(token);
  const [wrongEpoch] = await replay(reconnected, token, "expired-fixture:0", (frame) => frame.kind === "hello");
  assert.equal(wrongEpoch.resumed, false);
  const frames = await replay(reconnected, token, cursor, (frame) =>
    frame.kind === "message" && frame.threadId === receipt.threadId && frame.message?.text === answer,
  );
  assert.equal(frames[0].kind, "hello");
  assert.equal(frames[0].resumed, true);
  const messages = frames.filter((frame) => frame.kind === "message" && frame.threadId === receipt.threadId);
  assert.deepEqual(messages.slice(0, 2).map((frame) => frame.message.text), [text, answer]);
  assert.equal(messages[0].message.id, receipt.message.id);
  assert.ok(messages[0].seq < messages[1].seq);

  const revoked = await control(`/devices/${device.id}`, "DELETE");
  assert.equal(revoked.status, 200);
  await revoked.arrayBuffer();
  assert.equal(await reconnected.closed, 4001);
  assert.equal(reconnected.removed, true);
  await assert.rejects(connect(token), new SessionClosed(4001));
});

test("the reference phone pairs, sends, retries and replays chat through Node and Rust Companion", {
  skip: process.platform === "win32", timeout: 45_000,
}, async (t) => {
  const directory = await mkdtemp(join(tmpdir(), "omb-mobile-snapshot-"));
  let rust;
  let upstream;
  t.after(async () => {
    await waitForExit(rust, { signal: "SIGTERM" });
    await upstream?.close();
    await removeTempDir(directory);
  });
  const { stdout: seededHistory } = await promisify(execFile)(process.execPath, [seed, directory, "seed-history", randomUUID()], {
    env: { HOME: directory, OMB_DATA_DIR: directory, OMB_THREAD_ROWS: "off" },
    timeout: 15_000,
  });
  const { active: mainThread, firstTask: assetThread } = JSON.parse(seededHistory);
  await writeFile(join(directory, "environment-id"), randomUUID());
  const reply = "Reply from the mobile compatibility fixture";
  const owner = randomBytes(32).toString("base64url");
  const companionToken = randomBytes(32).toString("base64url");
  upstream = await launchVerificationServer({
    FAKE_CLAUDE_MODE: "happy",
    FAKE_CLAUDE_TOOL_CALLS: "[]",
    FAKE_CLAUDE_REPLIES: JSON.stringify([reply]),
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner,
    OMB_TEST_DESKTOP_COMPANION_TOKEN: companionToken,
  }, t.signal, undefined, undefined, undefined, undefined, [], undefined, undefined, (_config, target) => {
    copyVerificationWorkspace(directory, target);
  });

  const companionDir = join(directory, "rust-companion");
  const { stdout: seeded } = await promisify(execFile)(process.execPath, [companionSeed, "seed-local"], {
    env: { HOME: directory, OMB_COMPANION_DIR: companionDir },
    timeout: 10_000,
  });
  const direct = JSON.parse(seeded);
  const lanIp = process.env.OMB_TEST_COMPANION_LAN_IP;
  rust = spawn(binary, [], {
    env: {
      OMB_DESKTOP_PARENT: "1", OMB_DATA_DIR: directory, OMB_CONTRACT_TASK_WRITES: "1",
      OMB_CONTRACT_COMPANION_DIR: companionDir,
      ...(lanIp && { OMB_CONTRACT_COMPANION_LAN: `${lanIp}:0` }),
      OMB_COMPANION_NAME: "Direct fixture",
      OMB_APP_VERSION: "1.2.3-rc.1+fixture",
      OMB_CONTRACT_ENGINE_NODE: process.execPath, OMB_CONTRACT_ENGINE_REPLY: reply,
    },
    stdio: ["pipe", "pipe", "inherit"],
  });
  const lines = createInterface({ input: rust.stdout });
  t.after(() => lines.close());
  rust.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner, companionToken }) + "\n");
  const [announcement] = await once(lines, "line", { signal: AbortSignal.timeout(10_000) });
  assert.match(announcement, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  const rustUrl = announcement.split(" ").at(-1);

  const nodePhone = await pairReferencePhone(t, upstream.info.url, companionToken);
  const rustPhone = await pairReferencePhone(t, rustUrl, companionToken);
  const endpointsPath = "/api/companion/endpoints";
  const expectedHost = lanIp ?? "127.0.0.1";
  let expectedEndpoint = { url: rustUrl, kind: "lan", priority: 200 };
  const plainEndpoints = await fetch(rustUrl + endpointsPath, { signal: t.signal });
  assert.equal(plainEndpoints.status, 404);
  await plainEndpoints.arrayBuffer();
  function transportFrom(endpoints, value) {
    assert.deepEqual(endpoints, [expectedEndpoint]);
    const descriptor = parseDescriptor(value);
    assert.equal(descriptor.outcome, "ok");
    assert.equal(descriptor.descriptor.k, direct.key);
    return {
      url: new URL("/v1/e2e", endpoints[0].url.replace(/^http:/, "ws:")).href,
      remoteStatic: descriptor.transportKey,
    };
  }
  let transport;
  const nativePhone = {
    connect: (token) => dial({
      ...transport, transportByte: TRANSPORT_DIRECT,
      psk: psk(credentialHash(token), keyId(transport.remoteStatic)), app: "OpenMausBot",
    }),
  };
  const asOwner = { "x-openmausbot-desktop-owner": owner };
  const openInvitation = (headers) => fetch(rustUrl + "/__contract/companion/pairing", {
    method: "POST", headers, signal: t.signal,
  });
  for (const headers of [{}, { authorization: `Bearer ${direct.token}` }, {
    ...asOwner, origin: "https://example.invalid",
  }]) {
    const denied = await openInvitation(headers);
    assert.equal(denied.status, 403);
    await denied.arrayBuffer();
  }
  const invitationResponse = await openInvitation(asOwner);
  assert.equal(invitationResponse.status, 201);
  assert.equal(invitationResponse.headers.get("cache-control"), "private, no-store");
  const invitation = await invitationResponse.json();
  assert.deepEqual(invitation.e2e.descriptor, { v: 1, k: direct.key });
  assert.deepEqual(invitation.hosts, [expectedHost]);
  if (lanIp) {
    const origin = new URL(invitation.endpoints[0].url);
    assert.equal(origin.protocol, "http:");
    assert.equal(origin.hostname, expectedHost);
    assert.equal(origin.href, origin.origin + "/");
    assert.ok(Number(origin.port) > 0);
    assert.notEqual(origin.origin, rustUrl);
    expectedEndpoint = { ...expectedEndpoint, url: origin.origin };
    for (const [method, path] of [
      ["GET", "/api/health"],
      ["GET", snapshotPath],
      ["GET", endpointsPath],
      ["POST", "/__contract/companion/pairing"],
      ["DELETE", `/__contract/companion/devices/${direct.device}`],
    ]) {
      const blocked = await fetch(origin.origin + path, { method, headers: asOwner, signal: t.signal });
      assert.equal(blocked.status, 404, `${method} ${path}`);
      await blocked.arrayBuffer();
    }
    const foreignOrigin = await fetch(origin.origin + "/v1/e2e", {
      headers: { Origin: "https://example.invalid" }, signal: t.signal,
    });
    assert.equal(foreignOrigin.status, 403);
    await foreignOrigin.arrayBuffer();
  }
  transport = transportFrom(invitation.endpoints, invitation.e2e.descriptor);
  assert.match(invitation.code, /^\d{6}$/);
  assert.equal(invitation.token, invitation.pairing.token);
  await assert.rejects(nativePhone.connect(invitation.code), new SessionClosed(4001));

  const pairing = await nativePhone.connect(invitation.token);
  const parallelPairing = await nativePhone.connect(invitation.token);
  const replacedSession = await nativePhone.connect(direct.token);
  let nativeDevice;
  try {
    assert.equal((await http(pairing, "GET", "/api/health")).status, 200);
    assert.equal((await http(pairing, "GET", snapshotPath, { token: direct.otherToken })).status, 401);
    assert.equal((await http(pairing, "GET", endpointsPath)).status, 401);
    const redemption = {
      credential: invitation.token, deviceName: "Reference phone",
      pairRequestId: randomUUID(), replacesToken: direct.token,
    };
    const input = {
      headers: { "content-type": "application/json" },
      body: JSON.stringify(redemption),
    };
    const refused = await http(pairing, "POST", "/api/pair", {
      ...input, headers: { ...input.headers, Origin: "https://example.invalid" },
    });
    assert.equal(refused.status, 403);
    const malformed = await http(pairing, "POST", "/api/pair", {
      ...input, body: JSON.stringify({ credential: true }),
    });
    assert.equal(malformed.status, 400);
    assert.equal(json(malformed).code, "pairing_bad_request");
    const [accepted, retried] = await Promise.all([
      http(pairing, "POST", "/api/pair", input),
      http(parallelPairing, "POST", "/api/pair", input),
    ]);
    assert.equal(accepted.status, 201, accepted.body.toString());
    assert.equal(retried.status, 201, retried.body.toString());
    const paired = json(accepted);
    assert.deepEqual(json(retried), paired);
    assert.deepEqual(paired.e2e, { ...invitation.e2e.descriptor, routes: "local" });
    assert.deepEqual(paired.hosts, invitation.hosts);
    assert.deepEqual(paired.endpoints, invitation.endpoints);
    assert.equal(paired.device.name, "Reference phone");
    assert.equal(paired.device.cloudDesktopAccess, false);
    assert.equal(paired.device.browserControlAccess, false);
    assert.equal(accepted.headers["cache-control"], "private, no-store");
    const savedFleet = await readFile(join(companionDir, "devices.json"), "utf8");
    assert.ok(!savedFleet.includes(paired.token) && !savedFleet.includes(invitation.token));
    const saved = JSON.parse(savedFleet).devices.filter((row) => row.id === paired.device.id);
    assert.equal(saved.length, 1);
    assert.ok(Number.isFinite(saved[0].e2eAt) && saved[0].e2eAt > 0);
    for (const change of [{ pairRequestId: randomUUID() }, { credential: direct.otherToken }]) {
      const refusedReplay = await http(parallelPairing, "POST", "/api/pair", {
        ...input, body: JSON.stringify({ ...redemption, ...change }),
      });
      assert.equal(refusedReplay.status, 401);
      const denial = json(refusedReplay);
      assert.equal(denial.code, "pairing_not_open");
      assert.ok(!Object.hasOwn(denial, "token"));
    }
    nativePhone.token = paired.token;
    nativeDevice = paired.device.id;
    assert.notEqual(nativeDevice, direct.device);
    assert.equal(await replacedSession.closed, 4001);
    assert.ok(replacedSession.removed);
    assert.equal((await http(pairing, "GET", snapshotPath, { token: nativePhone.token })).status, 200);
    assert.equal((await http(parallelPairing, "GET", snapshotPath, { token: direct.otherToken })).status, 401);
    for (const options of [{}, { token: direct.otherToken }]) {
      assert.equal((await http(pairing, "GET", endpointsPath, options)).status, 401);
    }
    assert.equal((await http(pairing, "GET", endpointsPath, {
      token: nativePhone.token, headers: { Origin: "https://example.invalid" },
    })).status, 403);
    const discovered = await http(pairing, "GET", endpointsPath, { token: nativePhone.token });
    assert.equal(discovered.status, 200);
    assert.equal(discovered.headers["cache-control"], "private, no-store");
    const local = json(discovered);
    assert.deepEqual(local, {
      serverName: "Direct fixture", version: "1.2.3-rc.1+fixture",
      endpoints: [expectedEndpoint], e2e: paired.e2e,
    });
    transport = transportFrom(local.endpoints, local.e2e);
    const unaffected = await nativePhone.connect(direct.otherToken);
    try {
      const observed = await http(unaffected, "GET", endpointsPath, { token: direct.otherToken });
      assert.equal(observed.status, 200);
      assert.deepEqual(json(observed).e2e, invitation.e2e.descriptor);
    } finally {
      unaffected.shutdown();
    }
    const changed = await nodePhone.control(`/devices/${nodePhone.device.id}/routes`, "PUT", { routes: "local" });
    assert.equal(changed.status, 200);
    const { e2e: nodeState } = await changed.json();
    const reference = await nodePhone.connect(nodePhone.token);
    try {
      const response = await http(reference, "GET", endpointsPath, { token: nodePhone.token });
      assert.equal(response.status, 200);
      const node = json(response);
      assert.deepEqual(parseDescriptor(node.e2e).transportKey, parseDescriptor(nodeState.descriptor).transportKey);
      assert.deepEqual(node.endpoints.filter(({ kind }) => kind === "lan"), [
        { ...expectedEndpoint, url: nodePhone.plain },
      ]);
      assert.deepEqual({
        serverName: node.serverName, version: node.version,
        e2e: { ...node.e2e, k: direct.key },
      }, { serverName: local.serverName, version: local.version, e2e: local.e2e });
    } finally {
      reference.shutdown();
    }
    await assert.rejects(nativePhone.connect(invitation.token), new SessionClosed(4001));
    await assert.rejects(nativePhone.connect(direct.token), new SessionClosed(4001));
  } finally {
    pairing.shutdown();
    parallelPairing.shutdown();
    replacedSession.shutdown();
  }

  const snapshot = async (phone, path = snapshotPath) => {
    const session = await phone.connect(phone.token);
    try {
      const result = await http(session, "GET", path, { token: phone.token });
      assert.equal(result.status, 200, path);
      const { cursor, ...body } = json(result);
      assert.match(cursor, /^[\w-]+:\d+$/);
      assert.ok(body.bots[0]?.messages.some((row) => row.text === "Persisted reply"));
      assert.ok(!result.body.includes("fixture-private-provider-cursor"));
      return { cursor, body };
    } finally {
      session.shutdown();
    }
  };
  const [nodeSnapshot, rustSnapshot] = await Promise.all([snapshot(nodePhone), snapshot(rustPhone)]);
  assert.deepEqual(rustSnapshot.body, nodeSnapshot.body);
  const nativeStartup = "/api/bots?messages=50";
  const [startupNode, startupBridge, startupRust] = await Promise.all(
    [nodePhone, rustPhone, nativePhone].map((phone) => snapshot(phone, nativeStartup)),
  );
  assert.deepEqual(startupBridge.body, startupNode.body);
  assert.deepEqual(startupRust.body, startupNode.body);

  const readHistory = async (phone, { body }) => {
    const { threadId, messages } = body.bots[0];
    const anchor = messages.find((row) => row.text === "Persisted reply").id;
    const path = `/api/threads/${threadId}/messages`;
    const session = await phone.connect(phone.token);
    try {
      assert.equal((await http(session, "GET", path)).status, 401);
      const pages = [];
      for (const [route, status] of [
        [`${path}?limit=1`, 200],
        [`${path}?limit=1&before=${anchor}`, 200],
        [`${path}?limit=2&around=${anchor}`, 200],
        ["/api/threads/missing-conversation/messages", 404],
      ]) {
        const result = await http(session, "GET", route, { token: phone.token });
        assert.equal(result.status, status, result.body.toString());
        pages.push(json(result));
      }
      assert.equal(pages[0].messages[0].id, anchor);
      assert.ok(pages[0].hasMore);
      assert.equal(pages[1].messages[0].text, "Persisted request");
      return pages;
    } finally {
      session.shutdown();
    }
  };
  const referenceHistory = await readHistory(nodePhone, nodeSnapshot);
  assert.deepEqual(await readHistory(rustPhone, rustSnapshot), referenceHistory);

  const nativeSnapshot = await snapshot(nativePhone);
  assert.deepEqual(nativeSnapshot.body, nodeSnapshot.body);
  assert.deepEqual(await readHistory(nativePhone, nativeSnapshot), referenceHistory);

  const readAssets = async (phone) => {
    const session = await phone.connect(phone.token);
    try {
      const image = `/api/threads/${assetThread}/messages/alternate-screen/image`;
      const tool = `/api/threads/${assetThread}/messages/alternate-step/tool`;
      for (const path of [image, tool]) {
        assert.equal((await http(session, "GET", path)).status, 401);
      }
      const cases = [
        [image, 200, "image/png", "screen fixture"],
        [tool, 200, "application/json", { output: "a".repeat(999) + "🐁 and more" }],
        [`/api/threads/${mainThread}/messages/alternate-screen/image`, 404, "application/json", { error: "no image on that message" }],
        [`/api/threads/${assetThread}/messages/alternate-screen/tool`, 404, "application/json", { error: "no tool output on that message" }],
        ["/api/threads/missing-conversation/messages/alternate-screen/image", 404, "application/json", { error: "no such conversation" }],
      ];
      for (const [path, status, mime, expected] of cases) {
        const response = await http(session, "GET", path, { token: phone.token });
        assert.equal(response.status, status, path);
        assert.equal(response.headers["content-type"]?.split(";")[0], mime, path);
        assert.equal(response.headers["cache-control"], "private, no-store");
        if (mime === "image/png") {
          assert.equal(Number(response.headers["content-length"]), response.body.length);
          assert.deepEqual(response.body, Buffer.from(expected));
        } else {
          assert.deepEqual(json(response), expected);
        }
      }
    } finally {
      session.shutdown();
    }
  };
  await readAssets(nodePhone);
  await readAssets(rustPhone);
  await readAssets(nativePhone);
  const assetSession = await nativePhone.connect(nativePhone.token);
  try {
    const path = `/api/threads/${assetThread}/messages/alternate-screen`;
    for (const [method, route, status] of [
      ["GET", path + "/file", 404],
      ["HEAD", path + "/image", 404],
      ["GET", path + "/image/extra", 404],
    ]) {
      assert.equal((await http(assetSession, method, route, { token: nativePhone.token })).status, status);
    }
  } finally {
    assetSession.shutdown();
  }

  const text = "Send a text turn from the paired phone.";
  const readTurn = async (phone, { body, cursor }, checkBoundary = false) => {
    const { id, threadId, messages: before } = body.bots[0];
    const path = `/api/bots/${id}/messages`;
    const post = (session, body, token = phone.token) => http(session, "POST", path, {
      token, body: JSON.stringify(body), headers: { "content-type": "application/json" },
    });
    const sendId = randomUUID();
    const message = { text, threadId, sendId };
    const sending = await phone.connect(phone.token);
    let receipt;
    try {
      assert.equal((await post(sending, message, "")).status, 401);
      for (const [input, status, error] of [
        [{ text, sendId }, 409, "This bot has more than one thread. Update the OpenMausBot app on this device, then choose a thread and try again."],
        [{ ...message, threadId: null }, 400, "threadId must be a task id"],
        [{ ...message, threadId: randomUUID() }, 409, "the bot switched tasks before it could receive the message"],
        [{ ...message, sendId: null }, 400, "sendId must be a client-generated id"],
      ]) {
        const result = await post(sending, input);
        assert.equal(result.status, status, result.body.toString());
        assert.deepEqual(json(result), { error });
      }
      if (checkBoundary) {
        const sends = [
          [path, "wrong bearer", {}, 401],
          [path, phone.token, { origin: "https://example.invalid" }, 403],
          [`/api/bots/${id}/interrupt`, "wrong bearer", { "x-openmausbot-desktop-owner": owner }, 401],
          [`/api/bot-moves/${id}`, phone.token, { "x-openmausbot-desktop-owner": owner }, 404],
          [`/api/bots/%41/messages`, phone.token, {}, 404],
        ];
        for (const [route, token, headers, status] of sends) {
          const result = await http(sending, "POST", route, {
            token, headers: { "content-type": "application/json", ...headers },
            body: JSON.stringify(message),
          });
          assert.equal(result.status, status, result.body.toString());
        }
        const oversized = await post(sending, { ...message, text: "x".repeat(10_000) });
        assert.equal(oversized.status, 400, oversized.body.toString());
        assert.deepEqual(json(oversized), { error: "fixture requires a plain text message" });
      }
      const sent = await post(sending, message);
      receipt = json(sent);
      assert.equal(sent.status, 202, JSON.stringify(receipt));
      assert.equal(receipt.threadId, threadId);
      assert.equal(receipt.message.sendId, sendId);
    } finally {
      sending.shutdown();
    }
    const session = await phone.connect(phone.token);
    try {
      const frames = await replay(session, phone.token, cursor, (frame) =>
        frame.kind === "message" && frame.threadId === threadId && frame.message?.text === reply,
      );
      assert.equal(frames[0].kind, "hello");
      assert.equal(frames[0].resumed, true);
      const messages = frames.filter((frame) => frame.kind === "message" && frame.threadId === threadId);
      assert.equal(messages.length, 2);
      assert.equal(messages[0].message.id, receipt.message.id);
      assert.ok(messages[0].seq < messages[1].seq);
      const retried = await post(session, message);
      assert.equal(retried.status, 202, retried.body.toString());
      const { message: { requestPending, ...row }, ...envelope } = json(retried);
      assert.ok(requestPending === undefined || requestPending === false);
      assert.deepEqual({ ...envelope, message: row }, receipt);
      const conflict = await post(session, { ...message, text: "Different text" });
      assert.equal(conflict.status, 409, conflict.body.toString());
      assert.deepEqual(json(conflict), { error: "sendId already belongs to another message" });
      const after = await http(session, "GET", snapshotPath, { token: phone.token });
      assert.equal(after.status, 200);
      const persisted = json(after).bots[0].messages;
      assert.equal(persisted.filter((row) => row.sendId === sendId).length, 1);
      assert.equal(persisted.filter((row) => row.text === reply).length, before.filter((row) => row.text === reply).length + 1);
      return { sendId, messages: messages.map(({ message: { role, kind, text } }) => ({ role, kind, text })) };
    } finally {
      session.shutdown();
    }
  };
  const expected = await readTurn(nodePhone, nodeSnapshot);
  assert.deepEqual((await readTurn(rustPhone, rustSnapshot)).messages, expected.messages);
  const nativeTurn = await readTurn(nativePhone, await snapshot(nativePhone), true);
  assert.deepEqual(nativeTurn.messages, expected.messages);

  const active = await rustPhone.connect(rustPhone.token);
  const { req, response } = await openEvents(active, rustPhone.token, rustSnapshot.cursor);
  const closed = new Promise((resolve) => {
    response.on("error", () => {});
    response.once("close", resolve);
  });
  response.resume();
  try {
    await waitFor(async () => (await (await rustPhone.control("/state")).json())
      .connectedDeviceIds.includes(rustPhone.device.id), 2_000);
    const revoked = await rustPhone.control(`/devices/${rustPhone.device.id}`, "DELETE");
    assert.equal(revoked.status, 200);
    await revoked.arrayBuffer();
    assert.equal(await active.closed, 4001);
    assert.ok(active.removed);
    await closed;
    await assert.rejects(rustPhone.connect(rustPhone.token), new SessionClosed(4001));
  } finally {
    req.destroy();
  }

  const companionHeaders = {
    "x-openmausbot-companion": "1",
    "x-openmausbot-companion-device": rustPhone.device.id,
    "x-openmausbot-companion-auth": companionToken,
  };
  const { id: rustBot, threadId: rustThread } = rustSnapshot.body.bots[0];
  for (const headers of [
    { ...companionHeaders, "x-openmausbot-companion-auth": owner },
    { ...companionHeaders, "x-openmausbot-companion-device": "bad id" },
    { ...companionHeaders, "x-forwarded-for": "127.0.0.1" },
    { ...companionHeaders, "x-openmausbot-desktop-owner": owner },
    { "x-openmausbot-companion": "1" },
  ]) {
    for (const path of [snapshotPath, `/api/threads/${rustThread}/messages`]) {
      const response = await fetch(rustUrl + path, { headers, signal: t.signal });
      assert.equal(response.status, 403);
      await response.arrayBuffer();
    }
    const send = await fetch(`${rustUrl}/api/bots/${rustBot}/messages`, {
      method: "POST",
      headers: { ...headers, "content-type": "application/json" },
      body: JSON.stringify({ text, threadId: rustThread, sendId: randomUUID() }),
      signal: t.signal,
    });
    assert.equal(send.status, 403);
    await send.arrayBuffer();
    const task = await fetch(`${rustUrl}/api/bots/${rustBot}/tasks`, {
      method: "POST", headers: { ...headers, "content-type": "application/json" }, body: "{}", signal: t.signal,
    });
    assert.equal(task.status, 403);
    await task.arrayBuffer();
  }
  const sessionResponse = await fetch(rustUrl + "/api/auth/session", { headers: companionHeaders, signal: t.signal });
  assert.equal(sessionResponse.status, 403);
  await sessionResponse.arrayBuffer();
  const [nodeWrite, rustWrite] = await Promise.all([upstream.info.url, rustUrl].map(async (url) => {
    const write = await fetch(url + "/api/bots/fixture/tasks", {
      method: "POST", headers: { ...companionHeaders, "content-type": "application/json" },
      body: "{}", signal: t.signal,
    });
    return { status: write.status, body: await write.json() };
  }));
  assert.equal(nodeWrite.status, 404);
  assert.deepEqual(rustWrite, nodeWrite);

  const beforeRevoke = await snapshot(nativePhone);
  const [first, second, unaffected] = await Promise.all([
    nativePhone.connect(nativePhone.token),
    nativePhone.connect(nativePhone.token),
    nativePhone.connect(direct.otherToken),
  ]);
  const { req: nativeEvents, response: nativeStream } = await openEvents(first, nativePhone.token, beforeRevoke.cursor);
  nativeStream.on("error", () => {});
  nativeStream.resume();
  const nativeStreamClosed = new Promise((resolve) => nativeStream.once("close", resolve));
  const revokeTarget = `${rustUrl}/__contract/companion/devices/${nativeDevice}`;
  const revoke = (headers) => fetch(revokeTarget, {
    method: "DELETE", headers, signal: AbortSignal.timeout(5_000),
  });
  try {
    for (const headers of [{}, { authorization: `Bearer ${direct.token}` }, {
      ...asOwner, origin: "https://example.invalid",
    }]) {
      const result = await revoke(headers);
      assert.equal(result.status, 403);
      await result.arrayBuffer();
    }
    const file = join(companionDir, "devices.json");
    const saved = join(companionDir, "devices.saved.json");
    await rename(file, saved);
    await mkdir(file);
    try {
      const failed = await revoke(asOwner);
      assert.equal(failed.status, 500);
      await failed.arrayBuffer();
      assert.equal((await http(second, "GET", snapshotPath, { token: nativePhone.token })).status, 200);
    } finally {
      await rmdir(file);
      await rename(saved, file);
    }

    const removed = await revoke(asOwner);
    assert.equal(removed.status, 204);
    assert.deepEqual(await Promise.all([first.closed, second.closed]), [4001, 4001]);
    assert.ok(first.removed && second.removed);
    await nativeStreamClosed;
    assert.equal((await http(unaffected, "GET", snapshotPath, { token: direct.otherToken })).status, 200);
    await assert.rejects(nativePhone.connect(nativePhone.token), new SessionClosed(4001));
    const repeated = await revoke(asOwner);
    assert.equal(repeated.status, 404);
    await repeated.arrayBuffer();
  } finally {
    nativeEvents.destroy();
    first.shutdown();
    second.shutdown();
    unaffected.shutdown();
  }

  await waitForExit(rust, { signal: "SIGTERM" });
  assert.equal(rust.exitCode, 0);
  rust = undefined;
  if (lanIp) {
    for (const url of [rustUrl, expectedEndpoint.url]) {
      const { hostname, port } = new URL(url);
      const socket = createConnection({ host: hostname, port: Number(port) });
      try {
        await assert.rejects(once(socket, "connect", { signal: AbortSignal.timeout(3_000) }), {
          code: "ECONNREFUSED",
        });
      } finally {
        socket.destroy();
      }
    }
  }
  const registryReopened = spawn(process.execPath, [companionSeed, "verify-revoked"], {
    env: { HOME: directory, OMB_COMPANION_DIR: companionDir },
    stdio: ["pipe", "ignore", "inherit"],
  });
  registryReopened.stdin.end(JSON.stringify({ ...direct, revokedToken: nativePhone.token }));
  const [registryExit] = await once(registryReopened, "exit", { signal: AbortSignal.timeout(5_000) });
  assert.equal(registryExit, 0);
  const { stdout: reopened } = await promisify(execFile)(process.execPath, [seed, directory, "inspect-chat"], {
    env: { HOME: directory, OMB_DATA_DIR: directory, OMB_THREAD_ROWS: "off" },
    timeout: 10_000,
  });
  const nodeRows = JSON.parse(reopened).messages;
  const written = nodeRows.filter((row) => row.sendId === nativeTurn.sendId);
  assert.equal(written.length, 1);
  assert.equal(written[0].text, text);
  assert.equal(nodeRows.filter((row) => row.text === reply).length, 2);
});

test("a paired phone can mark a bot read while the engine is still working", {
  skip: process.platform === "win32", timeout: 45_000,
}, async (t) => {
  const directory = await mkdtemp(join(tmpdir(), "omb-read-probe-workspace-"));
  const owner = randomBytes(32).toString("base64url");
  const companionToken = randomBytes(32).toString("base64url");
  const wrapper = join(directory, "gated-node");
  const marker = join(directory, "entered");
  const release = join(directory, "release");
  const reply = "isolated probe reply";
  let rust;
  let upstream;
  t.after(async () => {
    await writeFile(release, "go");
    await waitForExit(rust, { signal: "SIGTERM" });
    await upstream?.close();
    await removeTempDir(directory);
  });
  const { stdout } = await promisify(execFile)(process.execPath, [seed, directory, "seed-http", randomUUID()], {
    env: { HOME: directory, OMB_DATA_DIR: directory, OMB_THREAD_ROWS: "off" },
    timeout: 15_000,
  });
  const { bot, active: threadId } = JSON.parse(stdout);
  await writeFile(join(directory, "environment-id"), randomUUID());
  const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
  await writeFile(wrapper, [
    "#!/bin/sh",
    '> "$HOME/entered"',
    'while [ ! -f "$HOME/release" ]; do /bin/sleep 0.01; done',
    "exec " + quote(process.execPath) + ' "$@"',
  ].join("\n") + "\n", { mode: 0o700 });
  upstream = await launchVerificationServer({
    FAKE_CLAUDE_MODE: "hang", FAKE_CLAUDE_RELEASE: release, FAKE_CLAUDE_TOOL_CALLS: "[]",
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_TEST_DESKTOP_COMPANION_TOKEN: companionToken,
  }, t.signal, undefined, undefined, undefined, undefined, [], undefined, undefined, (_, target) => {
    copyVerificationWorkspace(directory, target);
  });
  rust = spawn(binary, [], {
    env: { OMB_DESKTOP_PARENT: "1", OMB_DATA_DIR: directory, OMB_CONTRACT_TASK_WRITES: "1",
      OMB_CONTRACT_ENGINE_NODE: wrapper, OMB_CONTRACT_ENGINE_REPLY: reply },
    stdio: ["pipe", "pipe", "inherit"],
  });
  const lines = createInterface({ input: rust.stdout });
  t.after(() => lines.close());
  rust.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner, companionToken }) + "\n");
  const [announcement] = await once(lines, "line", { signal: AbortSignal.timeout(10_000) });
  const rustUrl = announcement.split(" ").at(-1);
  const [node, candidate] = await Promise.all([upstream.info.url, rustUrl].map(async (url) => {
    const phone = await pairReferencePhone(t, url, companionToken);
    const session = await phone.connect(phone.token);
    t.after(() => session.shutdown());
    return (route, body, token = phone.token) => http(session, "POST", `/api/bots/${bot}/${route}`, {
      token, headers: { "content-type": "application/json" }, body: JSON.stringify(body),
    });
  }));
  const send = { threadId, text: "Read while the engine is working", sendId: randomUUID() };
  assert.equal((await node("messages", send)).status, 202);
  const pending = candidate("messages", send);
  try {
    await waitFor(() => access(marker).then(() => true, () => false), 5_000);
    const read = { threadId, reason: "seen" };
    const [expected, actual] = await Promise.all([node("read", read), candidate("read", read)]);
    assert.equal(expected.status, 200);
    assert.equal(actual.status, expected.status, "while the provider is still held");
    for (const response of [expected, actual]) {
      const task = json(response).bot.tasks.find((task) => task.threadId === threadId);
      assert.equal(task.unread, false);
      assert.equal(task.resumeCursors, undefined);
    }
    assert.equal((await candidate("read", read, "")).status, 401);
    assert.equal((await candidate("read", { ...read, threadId: "missing" })).status, 404);
  } finally {
    await writeFile(release, "go");
    assert.equal((await pending).status, 202);
  }
});

test("a paired phone can cancel or steer queued sends and stop or restart a pinned Ask turn", {
  skip: process.platform === "win32", timeout: 45_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-mobile-stop-"));
  let upstream;
  let rust;
  t.after(async () => {
    await waitForExit(rust, { signal: "SIGTERM" });
    await upstream?.close();
    await removeTempDir(root);
  });
  const { stdout } = await promisify(execFile)(process.execPath, [seed, root, "seed-http", randomUUID()], {
    env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off" },
    timeout: 15_000,
  });
  const { bot, active: threadId, firstTask } = JSON.parse(stdout);
  const nodeRelease = join(root, "release-node");
  const rustRelease = join(root, "release-rust");
  const nodeSteerLog = join(root, "node-steer.jsonl");
  const rustSteerLog = join(root, "fixture-engine-steers.jsonl");
  const owner = randomBytes(32).toString("base64url");
  const companionToken = randomBytes(32).toString("base64url");
  const copyWorkspace = (_config, target) => {
    copyVerificationWorkspace(root, target);
  };
  upstream = await launchVerificationServer({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_TEST_DESKTOP_COMPANION_TOKEN: companionToken,
    FAKE_CLAUDE_MODE: "hang", FAKE_CLAUDE_RELEASE: nodeRelease, FAKE_CLAUDE_TOOL_CALLS: "[]",
    FAKE_CLAUDE_STEER_LOG: nodeSteerLog,
  }, t.signal, undefined, undefined, undefined, undefined, [], undefined, undefined, copyWorkspace);
  const nodePhone = await pairReferencePhone(t, upstream.info.url, companionToken);
  const fleet = join(root, "companion");
  const { stdout: device } = await promisify(execFile)(process.execPath, [companionSeed, "seed-local"], {
    env: { HOME: root, OMB_COMPANION_DIR: fleet }, timeout: 10_000,
  });
  const { key, token, otherToken } = JSON.parse(device);
  await writeFile(join(root, "environment-id"), randomUUID());
  rust = spawn(binary, [], {
    env: {
      OMB_DESKTOP_PARENT: "1", OMB_DATA_DIR: root, OMB_CONTRACT_TASK_WRITES: "1",
      OMB_CONTRACT_COMPANION_DIR: fleet, OMB_CONTRACT_ENGINE_NODE: process.execPath,
      OMB_CONTRACT_ENGINE_REPLY: "Fixture", FAKE_CLAUDE_RELEASE: rustRelease,
    },
    stdio: ["pipe", "pipe", "inherit"],
  });
  const lines = createInterface({ input: rust.stdout });
  t.after(() => lines.close());
  rust.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner, companionToken }) + "\n");
  const [ready] = await once(lines, "line", { signal: AbortSignal.timeout(10_000) });
  assert.match(ready, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  const url = ready.split(" ").at(-1);
  const remoteStatic = Buffer.from(key, "base64url");
  const rustPhone = {
    token,
    connect: (token) => dial({
      url: url.replace(/^http:/, "ws:") + "/v1/e2e", transportByte: TRANSPORT_DIRECT,
      remoteStatic, psk: psk(credentialHash(token), keyId(remoteStatic)), app: "OpenMausBot",
    }),
  };

  const exercise = async (phone, release, steerLog, { protectingDesktopQueue = false, mismatchedToken } = {}) => {
    let session = await phone.connect(phone.token);
    const post = (route, body, token = phone.token) => http(session, "POST", `/api/bots/${bot}/${route}`, {
      token, headers: { "content-type": "application/json" }, body: JSON.stringify(body),
    });
    const stop = async (body) => {
      const response = await post("interrupt", body);
      return { status: response.status, body: json(response) };
    };
    const start = async (text) => {
      const sendId = randomUUID();
      const response = await post("messages", { text, sendId, threadId });
      assert.equal(response.status, 202, response.body.toString());
      assert.equal(json(response).message.sendId, sendId);
      return sendId;
    };
    const history = async () => {
      const response = await http(session, "GET", `/api/threads/${threadId}/messages`, { token: phone.token });
      assert.equal(response.status, 200, response.body.toString());
      return json(response).messages;
    };
    try {
      const baseline = await http(session, "GET", snapshotPath, { token: phone.token });
      assert.equal(baseline.status, 200);
      const { cursor } = json(baseline);
      const stopNotes = (rows) => rows.filter((row) => row.tool?.name === "stopped: You stopped this.");
      const previousStops = stopNotes(await history()).length;
      const first = await start("Stop this request from a phone");
      const cancel = (id, body, token = phone.token) => http(session, "DELETE", `/api/bots/${bot}/queue/${id}`, {
        token, headers: { "content-type": "application/json" }, body: JSON.stringify(body),
      });
      const asDesktop = (method, route, body) => fetch(`${url}/api/bots/${bot}/${route}`, {
        method, signal: t.signal,
        headers: { "content-type": "application/json", "x-openmausbot-desktop-owner": owner },
        ...(method !== "GET" && method !== "HEAD" ? { body: JSON.stringify({ threadId, ...body }) } : {}),
      });
      let desktopQueueId;
      if (protectingDesktopQueue) {
        const desktopBody = {
          text: "Private desktop queue", followUp: "queue", sendId: randomUUID(),
        };
        const desktopSend = await asDesktop("POST", "messages", desktopBody);
        assert.equal(desktopSend.status, 202);
        desktopQueueId = (await desktopSend.json()).queueId;
        assert.match(desktopQueueId, /^[\w-]+$/);
        assert.equal((await cancel(desktopQueueId, { threadId })).status, 403);
        assert.equal((await cancel(randomUUID(), { threadId })).status, 403);
        const privateRetry = await post("messages", { ...desktopBody, threadId, followUp: "steer" });
        assert.equal(privateRetry.status, 409);
        assert.equal(json(privateRetry).queueId, undefined);
      }
      const unpinnedCancel = await cancel("unknown", {});
      assert.equal(unpinnedCancel.status, 409, unpinnedCancel.body.toString());
      assert.match(json(unpinnedCancel).error, /choose a thread and try again/);
      const queued = { text: "Cancel this waiting phone message", followUp: "queue", threadId, sendId: randomUUID() };
      const queuedResponse = await post("messages", queued);
      assert.equal(queuedResponse.status, 202, queuedResponse.body.toString());
      const receipt = json(queuedResponse);
      assert.match(receipt.queueId, /^[\w-]+$/);
      assert.deepEqual(receipt, { ok: true, threadId, queued: true, queueId: receipt.queueId, at: receipt.at });
      assert.ok(Number.isSafeInteger(receipt.at));
      assert.deepEqual(json(await post("messages", queued)), receipt);
      if (desktopQueueId) {
        assert.equal((await post(`queue/${desktopQueueId}/steer`, { threadId })).status, 403);
        const mixed = await post(`queue/${receipt.queueId}/steer`, { threadId });
        assert.equal(mixed.status, 200, mixed.body.toString());
        assert.deepEqual(json(mixed), { ok: true, queued: true, threadId });
      }
      assert.equal((await cancel(receipt.queueId, { threadId }, "")).status, 401);
      if (mismatchedToken) assert.equal((await cancel(receipt.queueId, { threadId }, mismatchedToken)).status, 401);
      assert.equal((await cancel(receipt.queueId, { threadId: firstTask })).status, 404);
      const frames = await replay(session, phone.token, cursor, (frame) =>
        frame.kind === "bot.queued" && frame.queues[threadId]?.some((item) => item.queueId === receipt.queueId));
      const queueEvents = frames.at(-1);
      const expectedQueue = { [threadId]: [{ queueId: receipt.queueId, text: queued.text }] };
      assert.deepEqual(queueEvents.queues, expectedQueue);
      assert.equal(frames.filter((frame) => frame.kind === "bot.queued").length, 1);
      const queuedSnapshot = await http(session, "GET", snapshotPath, { token: phone.token });
      assert.deepEqual(json(queuedSnapshot).botQueuedMessages, expectedQueue);
      const removed = await cancel(receipt.queueId, { threadId });
      assert.equal(removed.status, 200, removed.body.toString());
      assert.deepEqual(json(removed), { ok: true });
      assert.equal((await cancel(receipt.queueId, { threadId })).status, 404);
      assert.equal((await post("messages", queued)).status, 409);
      await replay(session, phone.token, `${cursor.split(":")[0]}:${queueEvents.seq}`, (frame) =>
        frame.kind === "bot.queued" && !frame.queues[threadId]);
      if (desktopQueueId) {
        const desktopCancel = await asDesktop("DELETE", `queue/${desktopQueueId}`, {});
        assert.equal(desktopCancel.status, 200);
        await desktopCancel.arrayBuffer();
      }
      assert.equal((await post("interrupt", { threadId }, "")).status, 401);
      if (mismatchedToken) assert.equal((await post("interrupt", { threadId }, mismatchedToken)).status, 401);
      const unpinned = await stop({});
      assert.equal(unpinned.status, 409);
      assert.match(unpinned.body.error, /choose a thread and try again/);
      const badId = await stop({ threadId: null });
      assert.deepEqual(badId, { status: 400, body: { error: "threadId must be a task id" } });
      assert.deepEqual(await stop({ threadId: "missing-thread" }), {
        status: 409, body: { error: "the bot switched tasks before it could be interrupted" },
      });
      const stopped = await stop({ threadId });
      assert.deepEqual(stopped, { status: 200, body: { ok: true } });
      const replayed = await replay(session, phone.token, cursor, (frame) =>
        frame.kind === "message" && frame.message?.tool?.name === "stopped: You stopped this.");
      const note = replayed.at(-1).message;
      assert.ok(note.turnId);
      const rows = await history();
      const firstRow = rows.find((row) => row.sendId === first);
      assert.equal(firstRow.requestCancelled, true);

      session.shutdown();
      session = await phone.connect(phone.token);
      assert.equal((await post("messages", queued)).status, 409);
      const secondCursor = json(await http(session, "GET", snapshotPath, { token: phone.token })).cursor;
      const second = await start("Let this phone request finish");
      const stale = await stop({ threadId, turnId: note.turnId });
      assert.deepEqual(stale, { status: 200, body: { ok: true, outcome: "already-stopped" } });
      if (!protectingDesktopQueue) {
        await replay(session, phone.token, secondCursor, (frame) => frame.event?.type === "turn.started");
      }
      const additions = ["First mobile steer detail", "Second mobile steer detail"].map((text) => ({
        text, threadId, sendId: randomUUID(), followUp: "queue",
      }));
      const ids = [];
      for (const addition of additions) {
        const response = await post("messages", addition);
        assert.equal(response.status, 202);
        const receipt = json(response);
        assert.equal(receipt.queued, true);
        ids.push(receipt.queueId);
      }
      const action = `queue/${ids[1]}/steer`;
      assert.equal((await post(action, { threadId }, "")).status, 401);
      if (mismatchedToken) assert.equal((await post(action, { threadId }, mismatchedToken)).status, 401);
      assert.equal((await post(action, {})).status, 409);
      assert.equal((await post(action, { threadId: firstTask })).status, 404);
      const attempts = await Promise.all([post(action, { threadId }), post(action, { threadId })]);
      assert.deepEqual(attempts.map(({ status }) => status).sort(), [200, 404], attempts.map((r) => r.body.toString()).join("\n"));
      const steered = json(attempts.find(({ status }) => status === 200));
      assert.deepEqual(steered.queueIds, ids);
      assert.equal(steered.steered, true);
      assert.equal(steered.threadId, threadId);
      assert.deepEqual(steered.messages.map((row) => [row.text, row.sendId, row.steered]),
        additions.map((body) => [body.text, body.sendId, true]));
      assert.deepEqual(json(await post("messages", additions[0])), {
        ok: true, steered: true, threadId, message: steered.messages[0],
      });
      const steerReplay = await replay(session, phone.token, secondCursor,
        (frame) => frame.kind === "message" && frame.message?.id === steered.messages[1].id);
      const removeFrame = steerReplay.find((frame) => frame.kind === "bot.queued" && !frame.queues[threadId]);
      assert.ok(removeFrame && removeFrame.seq < steerReplay.at(-1).seq);
      const parked = { text: "Keep this mobile message waiting", threadId, sendId: randomUUID(), followUp: "queue" };
      const parkedResponse = await post("messages", parked);
      assert.equal(parkedResponse.status, 202);
      const parkedReceipt = json(parkedResponse);
      assert.equal(parkedReceipt.queued, true);
      const now = { text: "Add only this mobile message now", threadId, sendId: randomUUID(), followUp: "steer" };
      assert.equal((await post("messages", now, "")).status, 401);
      if (mismatchedToken) assert.equal((await post("messages", now, mismatchedToken)).status, 401);
      const [immediate, retry] = await Promise.all([post("messages", now), post("messages", now)]);
      assert.equal(immediate.status, 202, immediate.body.toString());
      assert.equal(retry.status, 202, retry.body.toString());
      const directReceipt = json(immediate);
      assert.equal(directReceipt.steered, true, immediate.body.toString());
      assert.deepEqual(json(retry), directReceipt);
      const directRow = directReceipt.message;
      assert.equal(directRow.steered, true);
      assert.equal(directRow.queueId, undefined);
      assert.equal(directRow.text, now.text);
      assert.equal(directRow.sendId, now.sendId);
      assert.equal((await post("messages", { ...now, text: "Conflicting mobile steer" })).status, 409);
      assert.deepEqual(json(await post("messages", parked)), parkedReceipt);
      assert.equal((await cancel(parkedReceipt.queueId, { threadId })).status, 200);
      await waitFor(async () => (await readFile(steerLog, "utf8").catch((error) => {
        if (error.code === "ENOENT") return "";
        throw error;
      })).split("\n").length >= 3, 3_000);
      assert.deepEqual((await readFile(steerLog, "utf8")).trim().split("\n").map(JSON.parse),
        [additions.map((addition) => addition.text).join("\n\n"), now.text]);
      await writeFile(release, "release");
      await waitFor(async () => {
        const rows = await history();
        const request = rows.find((row) => row.sendId === second);
        return rows.some((row) => row.requestMessageId === request?.id && row.kind === "digest" && row.turnSucceeded);
      }, 4_000);
      const final = await history();
      assert.equal(stopNotes(final).length, previousStops + 1);
      const successor = final.find((row) => row.sendId === second);
      assert.equal(successor.requestCancelled, undefined);
      assert.ok(final.some((row) => row.requestMessageId === successor.id && row.text === "released"));
      assert.ok(final.every((row) => row.sendId !== queued.sendId));

      await unlink(release);
      const beforeRestart = json(await http(session, "GET", snapshotPath, { token: phone.token })).cursor;
      const interrupted = await start("Replace this running phone request");
      if (!protectingDesktopQueue) {
        await replay(session, phone.token, beforeRestart, (frame) => frame.event?.type === "turn.started");
      }
      const earlier = { text: "Keep this earlier mobile message", threadId, sendId: randomUUID(), followUp: "queue" };
      const earlierResult = await post("messages", earlier);
      assert.equal(earlierResult.status, 202);
      const earlierId = json(earlierResult).queueId;
      assert.match(earlierId, /^[\w-]+$/);
      const restart = { text: "Start over from this phone", threadId, sendId: randomUUID(), followUp: "restart" };
      assert.equal((await post("messages", restart, "")).status, 401);
      if (mismatchedToken) assert.equal((await post("messages", restart, mismatchedToken)).status, 401);
      if (protectingDesktopQueue) {
        const db = new DatabaseSync(join(root, "messages.db"));
        try {
          db.exec(`CREATE TRIGGER refuse_mobile_restart BEFORE INSERT ON chat_followups
            WHEN NEW.send_id = '${restart.sendId}'
            BEGIN SELECT RAISE(ABORT, 'fixture rejected mobile restart'); END;`);
          const denied = await post("messages", restart);
          assert.equal(denied.status, 500, denied.body.toString());
          const afterFailure = await history();
          const current = afterFailure.find((row) => row.sendId === interrupted);
          assert.equal(current.requestPending, true);
          assert.equal(current.requestCancelled, undefined);
          assert.equal(stopNotes(afterFailure).length, previousStops + 1);
        } finally {
          db.exec("DROP TRIGGER IF EXISTS refuse_mobile_restart");
          db.close();
        }
      }
      const restarts = await Promise.all([post("messages", restart), post("messages", restart)]);
      for (const reply of restarts) assert.equal(reply.status, 202, reply.body.toString());
      const receipts = restarts.map(json);
      const restartId = receipts.find((reply) => reply.queued)?.queueId;
      assert.match(restartId, /^[\w-]+$/);
      for (const receipt of receipts) assert.equal(receipt.queueId ?? receipt.message?.queueId, restartId);
      const restartFrames = await replay(session, phone.token, beforeRestart,
        (frame) => frame.kind === "message" && frame.message?.sendId === restart.sendId);
      const successorFrame = restartFrames.at(-1);
      const stopFrame = restartFrames.find((frame) => frame.kind === "message" && stopNotes([frame.message]).length);
      const queuedFrame = restartFrames.find((frame) => frame.kind === "bot.queued"
        && frame.queues[threadId]?.some((item) => item.queueId === restartId));
      assert.ok(queuedFrame && stopFrame && queuedFrame.seq < stopFrame.seq && stopFrame.seq < successorFrame.seq);

      session.shutdown();
      session = await phone.connect(phone.token);
      const restartRetry = await post("messages", restart);
      assert.equal(restartRetry.status, 202);
      assert.equal(json(restartRetry).message.queueId, restartId);
      assert.equal((await post("messages", { ...restart, text: "Changed restart text" })).status, 409);
      await writeFile(release, "release");
      const complete = await replay(session, phone.token, beforeRestart, (frame) =>
        frame.kind === "message" && frame.message?.kind === "digest"
        && frame.message.requestMessageId === successorFrame.message.id && frame.message.turnSucceeded);
      const afterRestart = await history();
      const interruptedRow = afterRestart.find((row) => row.sendId === interrupted);
      const followups = afterRestart.filter((row) => row.sendId === earlier.sendId || row.sendId === restart.sendId);
      assert.equal(interruptedRow.requestCancelled, true);
      assert.deepEqual(followups.map((row) => [row.sendId, row.queueId, row.requestCancelled]), [
        [earlier.sendId, earlierId, undefined], [restart.sendId, restartId, undefined],
      ]);
      assert.equal(stopNotes(afterRestart).length, previousStops + 2);
      const restartRows = afterRestart.filter((row) => [interruptedRow.id, followups[0].id, followups[1].id, complete.at(-1).message.id].includes(row.id));
      assert.equal(restartRows.length, 4);
      return { result: { unpinned, badId, stopped, stale, cancelled: firstRow.requestCancelled }, first, second, queued, steered, directRow, restartRows };
    } finally {
      session.shutdown();
    }
  };

  const bridgePhone = await pairReferencePhone(t, url, companionToken);
  const { result: expected } = await exercise(nodePhone, nodeRelease, nodeSteerLog);
  const throughBridge = await exercise(bridgePhone, rustRelease, rustSteerLog, { protectingDesktopQueue: true });
  assert.deepEqual(throughBridge.result, expected);
  await unlink(rustRelease);
  await unlink(rustSteerLog);
  const direct = await exercise(rustPhone, rustRelease, rustSteerLog, { protectingDesktopQueue: true, mismatchedToken: otherToken });
  assert.deepEqual(direct.result, expected);
  for (const [method, path] of [["POST", "interrupt"], ["DELETE", "queue/unknown"], ["POST", "queue/unknown/steer"]]) {
    const forged = await fetch(url + `/api/bots/${bot}/${path}`, {
      method, headers: { "content-type": "application/json", "x-openmausbot-companion": "1" },
      body: JSON.stringify({ threadId }), signal: t.signal,
    });
    assert.equal(forged.status, 403);
    await forged.arrayBuffer();
  }

  await waitForExit(rust, { signal: "SIGTERM" });
  assert.equal(rust.exitCode, 0);
  rust = undefined;
  const rollback = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner }, t.signal,
    undefined, undefined, undefined, undefined, [], undefined, undefined, copyWorkspace);
  try {
    for (const { queued } of [throughBridge, direct]) {
      const retry = await fetch(`${rollback.info.url}/api/bots/${bot}/messages`, {
        method: "POST", signal: t.signal,
        headers: { "content-type": "application/json", "x-openmausbot-desktop-owner": owner },
        body: JSON.stringify(queued),
      });
      assert.equal(retry.status, 409);
      assert.match((await retry.json()).error, /cancelled/);
    }
  } finally {
    await rollback.close();
  }
  const { stdout: reopened } = await promisify(execFile)(process.execPath, [seed, root, "inspect-chat"], {
    env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off" }, timeout: 10_000,
  });
  const messages = JSON.parse(reopened).messages;
  for (const { first, second, steered, directRow, restartRows } of [throughBridge, direct]) {
    const cancelled = messages.filter((row) => row.sendId === first);
    assert.equal(cancelled.length, 1);
    assert.equal(cancelled[0].requestCancelled, true);
    const completed = messages.find((row) => row.sendId === second);
    assert.equal(completed.requestCancelled, undefined);
    assert.ok(messages.some((row) => row.requestMessageId === completed.id && row.turnSucceeded));
    for (const row of [...steered.messages, directRow]) assert.deepEqual(messages.filter((item) => item.sendId === row.sendId), [row]);
    for (const row of restartRows) assert.deepEqual(messages.filter((item) => item.id === row.id), [row]);
  }
});

async function startDefaultRust(t, env, owner) {
  const child = spawn(defaultBinary, [], { env, stdio: ["pipe", "pipe", "inherit"] });
  const lines = createInterface({ input: child.stdout });
  t.after(() => lines.close());
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  const [announcement] = await once(lines, "line", { signal: AbortSignal.timeout(10_000) });
  assert.match(announcement, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  return { child, url: announcement.split(" ").at(-1) };
}

test("the default Rust binary refuses Companion settings it cannot honour without creating trust", {
  skip: process.platform === "win32", timeout: 30_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-default-companion-config-"));
  t.after(() => removeTempDir(root));
  await writeFile(join(root, "environment-id"), randomUUID());
  const fleet = join(root, "fleet");
  await mkdir(fleet, { mode: 0o700 });
  const desktop = { OMB_DESKTOP_PARENT: "1", OMB_DATA_DIR: root };
  const cases = [
    [{ OMB_COMPANION_LAN: "192.168.32.1:0" }, /OMB_COMPANION_LAN requires OMB_COMPANION_DIR/],
    [{ OMB_COMPANION_DIR: fleet }, /OMB_COMPANION_DIR requires desktop authorization/],
    [{ ...desktop, OMB_COMPANION_DIR: fleet, OMB_COMPANION_LAN: "0.0.0.0:0" }, /requires a private or link-local IPv4/],
    [{ ...desktop, OMB_COMPANION_DIR: fleet }, /No such file or directory/],
  ];
  for (const [env, message] of cases) {
    await assert.rejects(promisify(execFile)(defaultBinary, [], { env, timeout: 5_000 }), (error) => {
      assert.equal(error.code, 1, JSON.stringify(env));
      assert.match(error.stderr, message);
      return true;
    });
  }
  await assert.rejects(access(join(fleet, "e2e-key.json")), { code: "ENOENT" });
  await assert.rejects(access(join(fleet, "devices.json")), { code: "ENOENT" });
});

test("the default Rust binary serves paired phones the reads Node Companion serves", {
  skip: process.platform === "win32", timeout: 90_000,
}, async (t) => {
  const directory = await mkdtemp(join(tmpdir(), "omb-default-companion-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(directory);
  });
  const { stdout: seededHistory } = await promisify(execFile)(process.execPath, [seed, directory, "seed-history", randomUUID()], {
    env: { HOME: directory, OMB_DATA_DIR: directory, OMB_THREAD_ROWS: "off" }, timeout: 15_000,
  });
  const { active: mainThread, firstTask: assetThread } = JSON.parse(seededHistory);
  await writeFile(join(directory, "environment-id"), randomUUID());
  const goals = [
    { id: "legacy-goal", at: 100, role: "bot", kind: "goal.run", text: "Legacy goal card" },
    { id: "tied-goal-a", at: 300, role: "bot", kind: "goal.run", goalRun: { startedAt: 200 } },
    { id: "tied-goal-z", at: 300, role: "bot", kind: "goal.run", goalRun: { startedAt: 200 } },
  ];
  // The picture is larger than both the stream window (256 KiB) and the session's pending bytes (512 KiB).
  const files = {
    "44444444-4444-4444-8444-444444444444.jpg": randomBytes(700_000),
    "55555555-5555-4555-8555-555555555555.json": Buffer.from('{ "resumeCursors": {"claude":"kept"},  "vpsAlias": "kept" }\n'),
    "66666666-6666-4666-8666-666666666666.mp3": randomBytes(1_000),
  };
  const [picture, document, voice] = Object.keys(files);
  const sentFiles = [
    { id: "sent-picture", at: 120, role: "user", kind: "text", text: `<attached-image path="${picture}" name="Photo.jpg" />` },
    { id: "sent-document", at: 121, role: "user", kind: "text", text: `<attached-file path="${document}" name="data.json" />` },
    { id: "bot-picture", at: 122, role: "bot", kind: "text", text: "Here", attachments: [{ kind: "image", path: picture, name: "shot.jpg", mime: "image/jpeg" }] },
  ];
  const putFiles = async (root) => {
    await mkdir(join(root, "attachments"), { recursive: true, mode: 0o700 });
    for (const [name, bytes] of Object.entries(files)) await writeFile(join(root, "attachments", name), bytes, { mode: 0o600 });
  };
  await putFiles(directory);
  const db = new DatabaseSync(join(directory, "messages.db"));
  try {
    const insert = db.prepare("INSERT INTO messages (thread_id, id, at, role, kind, text, json) VALUES (?, ?, ?, ?, ?, ?, ?)");
    const previous = db.prepare("SELECT id, at FROM messages WHERE thread_id = ? ORDER BY rowid DESC LIMIT 1").get(mainThread);
    const insertRow = (thread, row) => insert.run(thread, row.id, row.at, row.role, row.kind, row.text ?? null, JSON.stringify(row));
    db.exec("BEGIN");
    for (const row of goals) insertRow(assetThread, row);
    insertRow(mainThread, { ...goals[0], id: "other-thread-goal" });
    for (const row of sentFiles) insertRow(assetThread, row);
    for (let index = 0; index < 2400; index++) {
      insertRow(assetThread, { id: "goal-unrelated-" + index, at: previous.at + index + 1, role: "bot", kind: "text" });
    }
    db.exec("COMMIT");
    let parentId = previous.id;
    for (let index = 0; index < 205; index++) {
      const row = { id: `full-history-${index}`, at: previous.at + index + 1, parentId, role: "bot", kind: "text", text: `History row ${index}` };
      insert.run(mainThread, row.id, row.at, row.role, row.kind, row.text, JSON.stringify(row));
      parentId = row.id;
    }
    const last = db.prepare("SELECT id, at FROM messages WHERE thread_id = ? ORDER BY rowid DESC LIMIT 1").get(mainThread);
    const row = { id: "phone-private-row", at: last.at, parentId: last.id, role: "bot", kind: "text", text: "Private fields",
      vpsAlias: "held-alias", meta: { sshAlias: "held-ssh", resumeCursors: { claude: "held-cursor" } } };
    db.prepare("INSERT INTO messages (thread_id, id, at, role, kind, text, json) VALUES (?, ?, ?, ?, ?, ?, ?)")
      .run(mainThread, row.id, row.at, row.role, row.kind, row.text, JSON.stringify(row));
    db.prepare("INSERT OR REPLACE INTO thread_state (thread_id, active_leaf_id) VALUES (?, ?)").run(mainThread, row.id);
  } finally {
    db.close();
  }
  const at = Date.now();
  await writeFile(join(directory, "place-inbox.json"), JSON.stringify({ version: 1, seenAsks: [], lines: [
    { id: "phone-news", botId: "gone-bot", threadId: "gone-thread", kind: "notice", from: "Gone", text: "News for the phone", at },
    { id: "phone-done", botId: "gone-bot", threadId: "gone-thread", kind: "message", from: "Gone", text: "Settled", at: at - 1, done: true, seen: true },
  ] }), { mode: 0o600 });
  const hiddenProvider = { driver: "claudeAgent", displayName: "Hidden fixture provider", hidden: true };
  const instances = {
    claude: { driver: "claudeAgent", displayName: "Fixture Claude", enabled: false },
    "hidden-fixture": hiddenProvider,
    groq: { driver: "groq", config: { model: "fixture-custom-model" } },
  };
  const configFixture = {
    threads: { maxConcurrentPerBot: 4, eventLogMaxBytes: 4294967296, eventLogRetentionDays: 3650 },
    instances,
    computerName: "Fixture Mac",
    features: { showToolCalls: true, threadTabs: true, suggestedReplies: false, pointAndAsk: true },
    privacy: { usageData: true, dailyCheckin: true },
    profile: { name: "Fixture Person", email: "private@example.invalid", aboutMe: "Private profile notes" },
    signIn: { admins: ["private@example.invalid"] },
    everyBotRules: "Private rules",
    openai: { key: "fixture-key-7R4K" },
    opencodeGo: { providerKeys: { FIXTURE_PROVIDER_TOKEN: "fixture-opencode-secret" } },
    openaiCompat: { customHeaders: { enabled: true, headers: [
      { name: "X-Fixture-Secret", value: "private-header-value", secret: true },
    ] } },
  };
  const configDocument = JSON.stringify(configFixture);
  await writeFile(join(directory, "config.json"), configDocument, { mode: 0o600 });
  const hostedPlanFile = "cloud-plan-tier.json";
  const hostedPlan = JSON.stringify({ v: 1, tier: "starter" });
  await writeFile(join(directory, hostedPlanFile), hostedPlan, { mode: 0o600 });
  const pausedFile = "paused-bots.json";
  const pausedRecord = JSON.stringify({
    v: 1, bots: ["first", "", 5, "second", "first", "🐭".repeat(101)],
    departments: ["Ops", "Support", "Ops", "🐭".repeat(100)], all: true,
  });
  await writeFile(join(directory, pausedFile), pausedRecord, { mode: 0o600 });
  const bannerFile = "workspace-banner.json";
  const bannerPath = join(directory, bannerFile);
  const bannerRecord = '{"name":"fixture-banner.png","width":12.0,"height":6e0}';
  await writeFile(bannerPath, bannerRecord);
  const owner = randomBytes(32).toString("base64url");
  const companionToken = randomBytes(32).toString("base64url");
  let nodeDirectory;
  const upstream = await launchVerificationServer({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_TEST_DESKTOP_COMPANION_TOKEN: companionToken,
  }, t.signal, undefined, undefined, undefined, undefined, [], undefined, undefined, (config, target) => {
    nodeDirectory = target;
    copyVerificationWorkspace(directory, target);
    copyFileSync(join(directory, "place-inbox.json"), join(target, "place-inbox.json"));
    copyFileSync(bannerPath, join(target, bannerFile));
    copyFileSync(join(directory, hostedPlanFile), join(target, hostedPlanFile));
    copyFileSync(join(directory, pausedFile), join(target, pausedFile));
    Object.assign(config, configFixture);
  });
  t.after(() => upstream.close());
  const nodePhone = await pairReferencePhone(t, upstream.info.url, companionToken);
  await putFiles(nodeDirectory);

  const companionDir = join(directory, "rust-companion");
  const { stdout: seeded } = await promisify(execFile)(process.execPath, [companionSeed, "seed-local"], {
    env: { HOME: directory, OMB_COMPANION_DIR: companionDir }, timeout: 10_000,
  });
  const direct = JSON.parse(seeded);
  rust = await startDefaultRust(t, {
    OMB_DESKTOP_PARENT: "1", OMB_DATA_DIR: directory, OMB_COMPANION_DIR: companionDir,
    OMB_COMPANION_NAME: "Default Rust", OMB_APP_VERSION: "1.2.3",
  }, owner);
  const asOwner = { "x-openmausbot-desktop-owner": owner };
  const ownerRoute = (path, method, headers) => fetch(rust.url + path, { method, headers, signal: AbortSignal.timeout(5_000) });
  for (const headers of [{}, { authorization: `Bearer ${direct.token}` }, { ...asOwner, origin: "https://example.invalid" }]) {
    const denied = await ownerRoute("/api/companion/pairing", "POST", headers);
    assert.equal(denied.status, 403);
    await denied.arrayBuffer();
  }
  for (const path of ["/__contract/companion/pairing"]) {
    const absent = await ownerRoute(path, "POST", asOwner);
    assert.ok([404, 405].includes(absent.status), path);
    await absent.arrayBuffer();
  }
  const untypedSessionPairing = await ownerRoute("/api/pair", "POST", asOwner);
  assert.equal(untypedSessionPairing.status, 415);
  await untypedSessionPairing.arrayBuffer();
  const invited = await ownerRoute("/api/companion/pairing", "POST", asOwner);
  assert.equal(invited.status, 201);
  assert.equal(invited.headers.get("cache-control"), "private, no-store");
  const invitation = await invited.json();
  assert.deepEqual(invitation.e2e.descriptor, { v: 1, k: direct.key });
  const remoteStatic = parseDescriptor(invitation.e2e.descriptor).transportKey;
  const rustPhone = {
    connect: (token) => dial({
      url: new URL("/v1/e2e", invitation.endpoints[0].url.replace(/^http:/, "ws:")).href,
      remoteStatic, transportByte: TRANSPORT_DIRECT,
      psk: psk(credentialHash(token), keyId(remoteStatic)), app: "OpenMausBot",
    }),
  };
  const pairing = await rustPhone.connect(invitation.token);
  try {
    const paired = await http(pairing, "POST", "/api/pair", {
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ credential: invitation.token, deviceName: "Default phone", pairRequestId: randomUUID() }),
    });
    assert.equal(paired.status, 201, paired.body.toString());
    const receipt = json(paired);
    rustPhone.token = receipt.token;
    rustPhone.device = receipt.device;
    assert.ok(!(await readFile(join(companionDir, "devices.json"), "utf8")).includes(receipt.token));
  } finally {
    pairing.shutdown();
  }

  const read = async (phone, path, init = {}) => {
    const session = await phone.connect(phone.token);
    try {
      const response = await http(session, init.method ?? "GET", path, { token: phone.token, ...init });
      const type = response.headers["content-type"]?.split(";")[0];
      const body = type === "application/json" ? json(response) : response.body.toString("base64");
      if (body && typeof body === "object" && !Array.isArray(body)) delete body.cursor;
      return { status: response.status, type, cache: response.headers["cache-control"], disposition: response.headers["content-disposition"], range: response.headers["content-range"], body };
    } finally {
      session.shutdown();
    }
  };
  const nodeSnapshot = await read(nodePhone, snapshotPath);
  assert.equal(nodeSnapshot.status, 200);
  const { body: { bots: [bot] } } = nodeSnapshot;
  const anchor = bot.messages.at(-2).id;
  const transcript = `/api/threads/${bot.threadId}/messages`;
  const routes = [
    snapshotPath, "/api/bots?messages=50",
    `${transcript}?limit=1`, `${transcript}?limit=1&before=${anchor}`, `${transcript}?limit=2&around=${anchor}`,
    "/api/threads/missing-conversation/messages",
    `/api/threads/${assetThread}/messages/alternate-screen/image`,
    `/api/threads/${assetThread}/messages/alternate-step/tool`,
    `/api/threads/${mainThread}/messages/alternate-screen/image`,
    "/api/inbox", "/api/inbox/count", "/api/instances/hidden",
    "/api/search?q=persisted", "/api/search?q=Persisted&limit=1", `/api/search?q=reply&threadId=${mainThread}`,
    "/api/search?q=reply&threadId=missing-conversation", "/api/search?q=",
    "/api/companion/pairing", "/api/devices", "/api/teams/x", "/api/auth/session", "/api/%62ots",
  ];
  const compared = [];
  for (const path of routes) {
    const [node, ours] = await Promise.all([read(nodePhone, path), read(rustPhone, path)]);
    assert.deepEqual(ours, node, path);
    compared.push([path, ours.status]);
  }
  assert.ok(compared.filter(([, status]) => status === 200).length >= 10, JSON.stringify(compared));
  const fileOf = (message, path, headers = { "content-type": "application/json" }) => [
    `/api/threads/${assetThread}/messages/${message}/file`, { method: "POST", headers, body: JSON.stringify({ path }) },
  ];
  const ranged = (range, status) => [`/api/attachments/${voice}`, { headers: { range } }, status];
  const fileReads = [
    ranged("bytes=0-99", 206), ranged(" bytes=900- ", 206), ranged("bytes=-10", 206), ranged("bytes=5000-", 416), ranged("bytes=0-1,5-6", 200),
    [`/api/attachments/${picture}`, {}, 200], [...fileOf("sent-picture", picture), 200], [...fileOf("bot-picture", picture), 200],
    [...fileOf("sent-document", document), 200], [...fileOf("sent-picture", document), 403], [...fileOf("sent-picture", "../config.json"), 403],
    [...fileOf("missing", picture), 404], [...fileOf("sent-picture", ""), 400], [...fileOf("sent-picture", picture, { "content-type": "text/plain" }), 415],
  ];
  for (const [path, init, status] of fileReads) {
    const [reference, candidate] = await Promise.all([read(nodePhone, path, init), read(rustPhone, path, init)]);
    assert.equal(reference.status, status, path + (init.body ?? init.headers?.range ?? ""));
    assert.deepEqual(candidate, reference, path + (init.body ?? init.headers?.range ?? ""));
  }
  assert.equal((await read(rustPhone, ...fileOf("sent-picture", picture))).body, files[picture].toString("base64"));
  const goalPath = "/api/threads/" + assetThread + "/goals";
  const goalReads = [
    [goalPath + "?limit=1", 200, { messages: [goals[2]], nextBefore: goals[2].id }],
    [goalPath + "?limit=1&before=" + goals[2].id, 200, { messages: [goals[1]], nextBefore: goals[1].id }],
    [goalPath + "?limit=1&before=" + goals[1].id, 200, { messages: [goals[0]], nextBefore: null }],
    [goalPath + "?before=", 404, { error: "no such goal" }],
    [goalPath + "?before=other-thread-goal", 404, { error: "no such goal" }],
    [goalPath + "?before=goal-unrelated-0", 404, { error: "no such goal" }],
    [goalPath + "?limit=0", 400, { error: "limit must be a positive whole number" }],
    ["/api/threads/missing-conversation/goals?limit=0", 404, { error: "no such conversation" }],
  ];
  for (const [path, status, body] of goalReads) {
    const [reference, candidate] = await Promise.all([read(nodePhone, path), read(rustPhone, path)]);
    assert.equal(reference.cache, "private, no-store");
    assert.deepEqual(reference.body, body, path);
    assert.equal(reference.status, status, path);
    assert.deepEqual(candidate, reference, path);
  }
  const hidden = await read(rustPhone, "/api/instances/hidden");
  assert.equal(hidden.status, 200);
  assert.deepEqual(hidden.body, {
    instances: [{ instanceId: "hidden-fixture", driverKind: hiddenProvider.driver, displayName: hiddenProvider.displayName }],
  });
  for (const path of [snapshotPath, `${transcript}?limit=1`]) {
    const phone = JSON.stringify((await read(rustPhone, path)).body);
    assert.ok(phone.includes("phone-private-row") && !phone.includes("held-"), path);
    const desktop = await fetch(rust.url + path, { headers: asOwner, signal: AbortSignal.timeout(5_000) });
    assert.match(await desktop.text(), /held-alias/, path);
  }
  const inbox = await read(rustPhone, "/api/inbox");
  assert.ok(inbox.body.rows.some((row) => row.id === "phone-news"));
  const [nodeInstances, rustInstances] = await Promise.all([
    read(nodePhone, "/api/instances"), read(rustPhone, "/api/instances"),
  ]);
  assert.equal(nodeInstances.status, 200);
  assert.equal(rustInstances.status, nodeInstances.status);
  assert.equal(rustInstances.type, nodeInstances.type);
  assert.equal(rustInstances.cache, nodeInstances.cache);
  assert.equal(nodeInstances.body.claudeSignIn, "in-app");
  assert.equal(rustInstances.body.claudeSignIn, nodeInstances.body.claudeSignIn);
  const pickerRows = ({ body }) => body.instances.map(
    ({ instanceId, displayName, driverKind, access, enabled }) =>
      ({ instanceId, displayName, driverKind, access, enabled }),
  );
  const engineFields = ({ body }) => body.instances.map(
    ({ instanceId, displayName, driverKind, access, enabled, models, capabilities }) =>
      ({ instanceId, displayName, driverKind, access, enabled, models, capabilities }),
  );
  assert.ok(nodeInstances.body.instances.some(({ instanceId }) => instanceId === "claude"));
  assert.ok(nodeInstances.body.instances.every(({ instanceId }) => instanceId !== "hidden-fixture"));
  assert.deepEqual(pickerRows(rustInstances), pickerRows(nodeInstances));
  const nodeEngineFields = engineFields(nodeInstances);
  const rustEngineFields = engineFields(rustInstances);
  assert.deepEqual(rustEngineFields[0], nodeEngineFields[0]);
  const modelCatalog = (rows, id) => rows.find(({ instanceId }) => instanceId === id).models;
  for (const id of [
    "xaiApi", "cerebras", "groq", "greenference", "mistral",
    "githubCopilot", "commandCode", "kiro", "devin", "minimaxCode", "qoderCli", "cline",
    "deepseek", "mistralVibe", "omp",
  ]) {
    assert.deepEqual(modelCatalog(rustEngineFields, id), modelCatalog(nodeEngineFields, id), id);
  }
  assert.equal(modelCatalog(rustEngineFields, "groq").default, "fixture-custom-model");
  const incomplete = nodeEngineFields
    .filter((row, index) => !isDeepStrictEqual(row, rustEngineFields[index]))
    .map(({ instanceId }) => instanceId);
  t.diagnostic(`paired catalog model or capability differences: ${incomplete.join(", ")}`);

  const [nodeBareBots, rustBareBots] = await Promise.all([
    read(nodePhone, "/api/bots"),
    read(rustPhone, "/api/bots"),
  ]);
  assert.equal(nodeBareBots.status, 200);
  assert.equal(Object.hasOwn(nodeBareBots.body.bots[0], "hasMore"), false);
  assert.equal(typeof bot.hasMore, "boolean");
  assert.ok(nodeBareBots.body.bots[0].messages.length > 200);
  assert.deepEqual(rustBareBots, nodeBareBots, "/api/bots without pagination");

  const configPath = "/api/config";
  const [nodeConfig, rustConfig] = await Promise.all([read(nodePhone, configPath), read(rustPhone, configPath)]);
  assert.equal(nodeConfig.status, 200);
  assert.equal(rustConfig.status, 200);
  assert.equal(rustConfig.type, nodeConfig.type);
  assert.equal(rustConfig.cache, nodeConfig.cache);
  for (const field of ["computerName", "onboarding", "billing", "localVm", "threads", "cloudStarter", "pausedBots", "pausedByPerson", "heldBots"]) {
    assert.deepEqual(rustConfig.body[field], nodeConfig.body[field], field);
  }
  for (const [field, enabled] of Object.entries({
    showToolCalls: true, threadTabs: true, suggestedReplies: false, promotions: true, pointAndAsk: true,
  })) {
    assert.equal(nodeConfig.body.features[field], enabled);
    assert.equal(rustConfig.body.features[field], nodeConfig.body.features[field], field);
  }
  assert.equal(nodeConfig.body.cloudStarter, false);
  assert.deepEqual(nodeConfig.body.pausedBots, []);
  assert.deepEqual(nodeConfig.body.pausedByPerson, {
    bots: ["first", "second"], departments: ["Ops", "Support", "🐭".repeat(100)], all: true,
  });
  assert.ok(nodeConfig.body.heldBots.includes(nodeBareBots.body.bots[0].id));
  assert.equal(await readFile(join(directory, pausedFile), "utf8"), pausedRecord);
  assert.equal(await readFile(join(directory, hostedPlanFile), "utf8"), hostedPlan);
  assert.deepEqual(nodeConfig.body.threads, configFixture.threads);
  assert.deepEqual(rustConfig.body.profile, { name: nodeConfig.body.profile.name, email: "" });
  assert.deepEqual(rustConfig.body.signIn, { admins: [], members: [] });
  assert.deepEqual(nodeConfig.body.membership, { authority: "local", pairingCodes: true });
  assert.deepEqual(nodeConfig.body.xResearch, { included: false });
  assert.deepEqual(rustConfig.body.xResearch, nodeConfig.body.xResearch);
  assert.deepEqual(rustConfig.body.membership, nodeConfig.body.membership);
  assert.deepEqual(rustConfig.body.privacy, {
    ...nodeConfig.body.privacy, usageData: false, dailyCheckin: false,
  });
  assert.equal(rustConfig.body.openai.configured, nodeConfig.body.openai.configured);
  assert.deepEqual(rustConfig.body.openai, { configured: true });
  assert.deepEqual(nodeConfig.body.opencodeGo, { configured: false, providerKeys: ["FIXTURE_PROVIDER_TOKEN"] });
  assert.deepEqual(rustConfig.body.opencodeGo, { configured: nodeConfig.body.opencodeGo.configured, providerKeys: [] });
  assert.deepEqual(rustConfig.body.openaiCompat.customHeaders, { configured: true });
  assert.doesNotMatch(JSON.stringify(rustConfig.body), /7R4K|last4|private@example.invalid|Private profile notes|Private rules|private-header-value|FIXTURE_PROVIDER_TOKEN|fixture-opencode-secret/);
  assert.equal(await readFile(join(directory, "config.json"), "utf8"), configDocument);
  assert.deepEqual(nodeConfig.body.workspaceBanner, {
    version: "UleECk1p354ci2nI", width: 12, height: 6,
  });
  assert.deepEqual(rustConfig.body.workspaceBanner, nodeConfig.body.workspaceBanner);
  assert.equal(await readFile(bannerPath, "utf8"), bannerRecord);
  const linkedRecord = join(directory, "linked-banner-record");
  await rename(bannerPath, linkedRecord);
  await symlink(linkedRecord, bannerPath);
  const linkedConfig = await read(rustPhone, configPath);
  assert.equal(linkedConfig.status, 200);
  assert.equal(linkedConfig.body.workspaceBanner, null);
  assert.equal(await readFile(linkedRecord, "utf8"), bannerRecord);
  if (process.platform === "darwin") {
    const { defaultBotThreads } = await importUpstream("server/bot-thread-limits.ts");
    const malformed = JSON.stringify({
      ...configFixture, threads: { ...configFixture.threads, maxConcurrentPerBot: "4" },
    });
    await writeFile(join(directory, "config.json"), malformed);
    const fallback = await read(rustPhone, configPath);
    assert.equal(fallback.status, 200);
    assert.deepEqual(fallback.body.threads, {
      maxConcurrentPerBot: defaultBotThreads({ memoryGate: false, totalBytes: totalmem() }),
    });
    assert.equal(await readFile(join(directory, "config.json"), "utf8"), malformed);
  }
  t.diagnostic(`config fields present only in Node: ${Object.keys(nodeConfig.body).filter((field) => !(field in rustConfig.body)).sort().join(", ")}`);
  t.diagnostic(`config fields with different values: ${Object.keys(rustConfig.body).filter((field) => !isDeepStrictEqual(rustConfig.body[field], nodeConfig.body[field])).sort().join(", ")}`);

  const [nodeActivity, rustActivity] = await Promise.all([
    read(nodePhone, "/api/push/activity"),
    read(rustPhone, "/api/push/activity"),
  ]);
  assert.equal(nodeActivity.status, 200);
  assert.deepEqual(rustActivity, nodeActivity);

  const differences = [];
  for (const path of ["/api/live/call", "/api/instances", "/api/limit-resets"]) {
    const [node, ours] = await Promise.all([read(nodePhone, path), read(rustPhone, path)]);
    if (!isDeepStrictEqual(ours, node)) differences.push(`${path} ${node.status}->${ours.status}`);
  }
  t.diagnostic(`published-app routes that differ from Node: ${differences.join(", ")}`);

  for (const [method, path] of [["POST", `/api/companion/pairing`], ["DELETE", `/api/companion/devices/${direct.device}`]]) {
    const [node, ours] = await Promise.all([read(nodePhone, path, { method }), read(rustPhone, path, { method })]);
    assert.deepEqual(ours, node, `${method} ${path}`);
    assert.equal(ours.status, 403);
  }
  const unpaired = await rustPhone.connect(rustPhone.token);
  try {
    for (const path of [snapshotPath, "/api/inbox", "/api/instances", "/api/instances/hidden", "/api/search?q=persisted", configPath]) {
      assert.equal((await http(unpaired, "GET", path)).status, 401, path);
      assert.equal((await http(unpaired, "GET", path, { token: rustPhone.token, headers: { Origin: "https://example.invalid" } })).status, 403, path);
    }
    const before = await read(rustPhone, transcript);
    assert.equal(before.status, 200);
    const sendId = randomUUID();
    const send = (target) => http(unpaired, "POST", `/api/bots/${bot.id}/messages`, {
      token: rustPhone.token, headers: { "content-type": "application/json" },
      body: JSON.stringify({ text: "unsupported fresh send", sendId, ...target }),
    });
    const unpinned = await send({});
    assert.equal(unpinned.status, 409);
    assert.match(json(unpinned).error, /choose a thread and try again/);
    const held = await send({ threadId: bot.threadId });
    assert.equal(held.status, 409);
    assert.equal(json(held).code, "bot_held");
    const pausedPath = join(directory, pausedFile);
    await writeFile(pausedPath, JSON.stringify({ v: 1, bots: [], departments: [], all: false }));
    try {
      const unsupported = await send({ threadId: bot.threadId });
      assert.equal(unsupported.status, 503);
      assert.deepEqual(json(unsupported), { error: "message dispatch is unavailable" });
    } finally {
      await writeFile(pausedPath, pausedRecord);
    }
    assert.deepEqual(await read(rustPhone, transcript), before);
  } finally {
    unpaired.shutdown();
  }

  const replayHello = async (phone, cursor) => {
    const session = await phone.connect(phone.token);
    try {
      const [hello] = await replay(session, phone.token, cursor, (frame) => frame.kind === "hello");
      return hello;
    } finally {
      session.shutdown();
    }
  };
  const nodeCursor = json(await (async () => {
    const session = await nodePhone.connect(nodePhone.token);
    try { return await http(session, "GET", snapshotPath, { token: nodePhone.token }); } finally { session.shutdown(); }
  })()).cursor;
  const rustCursor = json(await (async () => {
    const session = await rustPhone.connect(rustPhone.token);
    try { return await http(session, "GET", snapshotPath, { token: rustPhone.token }); } finally { session.shutdown(); }
  })()).cursor;
  for (const [node, ours] of [[nodeCursor, rustCursor], ["expired-epoch:0", "expired-epoch:0"]]) {
    const [nodeHello, rustHello] = await Promise.all([replayHello(nodePhone, node), replayHello(rustPhone, ours)]);
    assert.deepEqual({ ...rustHello, cursor: undefined }, { ...nodeHello, cursor: undefined });
  }

  const [streaming, second, unaffected] = await Promise.all([
    rustPhone.connect(rustPhone.token), rustPhone.connect(rustPhone.token), rustPhone.connect(direct.otherToken),
  ]);
  const { req, response } = await openEvents(streaming, rustPhone.token, rustCursor);
  response.on("error", () => {});
  response.resume();
  const streamClosed = new Promise((resolve) => response.once("close", resolve));
  try {
    for (const headers of [{}, { ...asOwner, origin: "https://example.invalid" }]) {
      const denied = await ownerRoute(`/api/companion/devices/${rustPhone.device.id}`, "DELETE", headers);
      assert.equal(denied.status, 403);
      await denied.arrayBuffer();
    }
    const revoked = await ownerRoute(`/api/companion/devices/${rustPhone.device.id}`, "DELETE", asOwner);
    assert.equal(revoked.status, 204);
    assert.deepEqual(await Promise.all([streaming.closed, second.closed]), [4001, 4001]);
    assert.ok(streaming.removed && second.removed);
    await streamClosed;
    await assert.rejects(rustPhone.connect(rustPhone.token), new SessionClosed(4001));
    assert.equal((await http(unaffected, "GET", snapshotPath, { token: direct.otherToken })).status, 200);
    const repeated = await ownerRoute(`/api/companion/devices/${rustPhone.device.id}`, "DELETE", asOwner);
    assert.equal(repeated.status, 404);
    await repeated.arrayBuffer();
  } finally {
    req.destroy();
    streaming.shutdown();
    second.shutdown();
  }

  const lingering = await rustPhone.connect(direct.otherToken);
  const goingAway = lingering.closed;
  await waitForExit(rust.child, { signal: "SIGTERM" });
  assert.equal(rust.child.exitCode, 0);
  rust = undefined;
  assert.equal(await goingAway, 1000);
  unaffected.shutdown();
  const { port } = new URL(invitation.endpoints[0].url);
  const socket = createConnection({ host: "127.0.0.1", port: Number(port) });
  try {
    await assert.rejects(once(socket, "connect", { signal: AbortSignal.timeout(3_000) }), { code: "ECONNREFUSED" });
  } finally {
    socket.destroy();
  }
  const reopened = spawn(process.execPath, [companionSeed, "verify-revoked"], {
    env: { HOME: directory, OMB_COMPANION_DIR: companionDir }, stdio: ["pipe", "ignore", "inherit"],
  });
  reopened.stdin.end(JSON.stringify({ ...direct, token: rustPhone.token, revokedToken: rustPhone.token }));
  const [exit] = await once(reopened, "exit", { signal: AbortSignal.timeout(5_000) });
  assert.equal(exit, 0);
});

test("the default Rust Companion manages only its phone's stored push activity", {
  skip: process.platform === "win32", timeout: 45_000,
}, async (t) => {
  const directory = await mkdtemp(join(tmpdir(), "omb-push-activity-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(directory);
  });
  const owner = randomBytes(32).toString("base64url");
  const companionToken = randomBytes(32).toString("base64url");
  const upstream = await launchVerificationServer({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_TEST_DESKTOP_COMPANION_TOKEN: companionToken,
  }, t.signal);
  t.after(() => upstream.close());
  const nodePhone = await pairReferencePhone(t, upstream.info.url, companionToken);
  const companionDir = join(directory, "companion");
  const { stdout } = await promisify(execFile)(process.execPath, [companionSeed, "seed-local"], {
    env: { HOME: directory, OMB_COMPANION_DIR: companionDir }, timeout: 10_000,
  });
  const direct = JSON.parse(stdout);
  const path = "/api/push/activity";
  const registration = {
    scheme: "openmausbot", headlines: { needsYou: "{name} needs you", working: "{name} is working" },
    startToken: "a".repeat(64), activities: [{ botId: "reference-bot", token: "b".repeat(64) }],
  };
  const original = await nodePhone.connect(nodePhone.token);
  let expected;
  try {
    const registered = await http(original, "PUT", path, {
      token: nodePhone.token, headers: { "content-type": "application/json" }, body: JSON.stringify(registration),
    });
    assert.equal(registered.status, 200, registered.body.toString());
    expected = await http(original, "GET", path, { token: nodePhone.token });
    assert.equal(expected.status, 200);
  } finally {
    original.shutdown();
  }
  const expectedBody = {
    push: "no-account", activity: {
      scheme: registration.scheme, headlines: registration.headlines, ongoing: false,
      kinds: ["needsYou", "working"], activities: ["reference-bot"], canStart: true,
    },
  };
  assert.deepEqual(json(expected), expectedBody);
  const nodeStore = JSON.parse(await readFile(join(upstream.info.dataDir, "push-activity.json"), "utf8"));
  assert.equal(nodeStore.phones[0].key, "companion:" + nodePhone.device.id);
  nodeStore.phones[0].key = "companion:" + direct.device;
  const store = join(directory, "push-activity.json");
  const storeBytes = JSON.stringify(nodeStore);
  await writeFile(store, storeBytes, { mode: 0o600 });
  await writeFile(join(directory, "environment-id"), randomUUID());
  const rustEnv = { OMB_DESKTOP_PARENT: "1", OMB_DATA_DIR: directory, OMB_COMPANION_DIR: companionDir };
  rust = await startDefaultRust(t, rustEnv, owner);
  const connect = (token) => {
    const key = Buffer.from(direct.key, "base64url");
    return dial({
      url: rust.url.replace(/^http:/, "ws:") + "/v1/e2e", remoteStatic: key, transportByte: TRANSPORT_DIRECT,
      psk: psk(credentialHash(token), keyId(key)), app: "OpenMausBot",
    });
  };
  const paired = await connect(direct.token);
  try {
    const response = await http(paired, "GET", path, { token: direct.token });
    assert.equal(response.status, expected.status);
    assert.equal(response.headers["cache-control"], expected.headers["cache-control"]);
    assert.deepEqual(json(response), expectedBody);
    assert.equal((await http(paired, "GET", path)).status, 401);
  } finally {
    paired.shutdown();
  }
  const sibling = await connect(direct.otherToken);
  try {
    const response = await http(sibling, "GET", path + "?device=" + direct.device, { token: direct.otherToken });
    assert.equal(response.status, 200);
    assert.deepEqual(json(response), { push: "no-account", activity: null });
  } finally {
    sibling.shutdown();
  }
  const forged = await fetch(rust.url + path, { headers: {
    "x-openmausbot-desktop-owner": owner, "x-openmausbot-companion-device": direct.device,
  }, signal: t.signal });
  assert.equal(forged.status, 403);
  assert.equal(forged.headers.get("cache-control"), "no-store");
  assert.deepEqual(await forged.json(), { error: "forbidden: invalid companion request", errorKey: "serverError.auth.invalidCompanion" });
  assert.equal(await readFile(store, "utf8"), storeBytes);

  const updated = { ...registration, startToken: "A".repeat(64), ongoing: true };
  const put = (connection, token, body) => http(connection, "PUT", path, {
    token, headers: { "content-type": "application/json" }, body: JSON.stringify(body),
  });
  const nodeWriter = await nodePhone.connect(nodePhone.token);
  const rustWriter = await connect(direct.token);
  const siblingWriter = await connect(direct.otherToken);
  try {
    for (const body of [{ ...updated, device: direct.device }, updated]) {
      const reference = await put(nodeWriter, nodePhone.token, body);
      const result = await put(rustWriter, direct.token, body);
      assert.equal(result.status, reference.status);
      assert.deepEqual(json(result), json(reference));
    }
    assert.deepEqual(
      JSON.parse(await readFile(store, "utf8")).phones[0].registration,
      JSON.parse(await readFile(join(upstream.info.dataDir, "push-activity.json"), "utf8")).phones[0].registration,
    );
    assert.equal(JSON.parse(await readFile(store, "utf8")).phones[0].registration.startToken, "a".repeat(64));
    assert.equal((await http(siblingWriter, "DELETE", path + "?device=" + direct.device, { token: direct.otherToken })).status, 200);
    assert.equal(json(await http(rustWriter, "GET", path, { token: direct.token })).activity.ongoing, true);
    const referenceDelete = await http(nodeWriter, "DELETE", path, { token: nodePhone.token });
    const resultDelete = await http(rustWriter, "DELETE", path, { token: direct.token });
    assert.equal(resultDelete.status, referenceDelete.status);
    assert.deepEqual(json(resultDelete), json(referenceDelete));
    assert.deepEqual(JSON.parse(await readFile(store, "utf8")).phones, []);
    await writeFile(store, JSON.stringify({ version: 2, phones: [] }), { mode: 0o600 });
    assert.equal((await put(rustWriter, direct.token, registration)).status, 500);
    assert.equal(JSON.parse(await readFile(store, "utf8")).version, 2);
    await writeFile(store, storeBytes, { mode: 0o600 });
    assert.equal((await put(rustWriter, direct.token, updated)).status, 200);
  } finally {
    nodeWriter.shutdown();
    rustWriter.shutdown();
    siblingWriter.shutdown();
  }

  await waitForExit(rust.child, { signal: "SIGTERM" });
  const rollback = await launchVerificationServer({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_TEST_DESKTOP_COMPANION_TOKEN: companionToken,
  }, t.signal, undefined, undefined, undefined, undefined, [], undefined, undefined,
  (_config, dataDir) => copyFileSync(store, join(dataDir, "push-activity.json")));
  const rollbackStore = join(rollback.info.dataDir, "push-activity.json");
  let rollbackBytes;
  try {
    const headers = {
      "x-openmausbot-companion": "1",
      "x-openmausbot-companion-device": direct.device,
      "x-openmausbot-companion-auth": companionToken,
    };
    const loaded = await fetch(rollback.info.url + path, { headers, signal: t.signal });
    assert.equal(loaded.status, 200);
    assert.deepEqual(await loaded.json(), {
      ...expectedBody, activity: { ...expectedBody.activity, ongoing: true },
    });
    const rewritten = await fetch(rollback.info.url + path, {
      method: "PUT", headers: { ...headers, "content-type": "application/json" },
      body: JSON.stringify(registration), signal: t.signal,
    });
    assert.equal(rewritten.status, 200);
    assert.deepEqual(await rewritten.json(), expectedBody);
    rollbackBytes = await readFile(rollbackStore);
    assert.equal(JSON.parse(rollbackBytes).phones[0].key, "companion:" + direct.device);
  } finally {
    await rollback.close();
  }
  await writeFile(store, rollbackBytes, { mode: 0o600 });
  rust = await startDefaultRust(t, rustEnv, owner);
  const rolledForward = await connect(direct.token);
  try {
    const response = await http(rolledForward, "GET", path, { token: direct.token });
    assert.equal(response.status, 200);
    assert.deepEqual(json(response), expectedBody);
  } finally {
    rolledForward.shutdown();
  }

  const post = (path, body, headers = {}) => fetch(rust.url + path, {
    method: "POST", signal: t.signal, headers: { "content-type": "application/json", origin: rust.url, ...headers },
    body: JSON.stringify(body),
  });
  const pair = async (cookie) => {
    const invitation = await post("/api/auth/pairing", { scopes: ["client"] }, { "x-openmausbot-desktop-owner": owner });
    assert.equal(invitation.status, 200);
    const { code } = await invitation.json();
    const result = await post("/api/auth/pair", { code, cookie, label: "Push activity", attemptId: randomUUID() });
    assert.equal(result.status, 200);
    return { body: await result.json(), cookie: result.headers.get("set-cookie")?.split(";", 1)[0] };
  };
  const native = await pair(false);
  const browser = await pair(true);
  nodeStore.phones = JSON.parse(await readFile(store, "utf8")).phones;
  nodeStore.phones.push({ key: "session:" + native.body.session.id, updatedAt: 123, registration });
  const withNative = JSON.stringify(nodeStore);
  await writeFile(store, withNative, { mode: 0o600 });
  await writeFile(join(directory, "config.json"), JSON.stringify({ features: { phonePush: false } }), { mode: 0o600 });
  const nativeHeaders = { authorization: `Bearer ${native.body.token}` };
  const disabled = await fetch(rust.url + path, { headers: nativeHeaders, signal: t.signal });
  assert.equal(disabled.status, 200);
  assert.deepEqual(await disabled.json(), { ...expectedBody, push: "off" });
  assert.equal(disabled.headers.get("cache-control"), "no-store");
  const inCookie = await fetch(rust.url + path, { headers: { cookie: browser.cookie }, signal: t.signal });
  assert.equal(inCookie.status, 200);
  assert.deepEqual(await inCookie.json(), { push: "off", activity: null });
  const revoked = await fetch(rust.url + "/api/auth/sessions/" + native.body.session.id, {
    method: "DELETE", headers: { "x-openmausbot-desktop-owner": owner, origin: rust.url }, signal: t.signal,
  });
  assert.equal(revoked.status, 200);
  await revoked.arrayBuffer();
  const expired = await fetch(rust.url + path, { headers: nativeHeaders, signal: t.signal });
  assert.equal(expired.status, 401);
  await expired.arrayBuffer();
  assert.equal(await readFile(store, "utf8"), withNative);

  await waitForExit(rust.child, { signal: "SIGTERM" });
  const sessionFile = join(directory, "sessions.json");
  const sessions = JSON.parse(await readFile(sessionFile, "utf8"));
  const browserRow = sessions.sessions.find((row) => row.id === browser.body.session.id);
  assert.ok(browserRow);
  browserRow.cookieOnly = true;
  await writeFile(sessionFile, JSON.stringify(sessions), { mode: 0o600 });
  rust = await startDefaultRust(t, rustEnv, owner);
  const restored = await connect(direct.token);
  try {
    assert.deepEqual(json(await http(restored, "GET", path, { token: direct.token })), { ...expectedBody, push: "off" });
  } finally {
    restored.shutdown();
  }
  const browserOnly = await fetch(rust.url + path, { headers: { cookie: browser.cookie }, signal: t.signal });
  assert.equal(browserOnly.status, 403);
  assert.deepEqual(await browserOnly.json(), { error: "Only a paired phone can register for alerts, and only for itself." });
});

test("the default Rust binary restores saved limit holds for paired phones", {
  skip: process.platform === "win32", timeout: 45_000,
}, async (t) => {
  const directory = await mkdtemp(join(tmpdir(), "omb-default-limit-holds-"));
  const owner = randomBytes(32).toString("base64url");
  const companionToken = randomBytes(32).toString("base64url");
  const companionDir = join(directory, "companion");
  const holdsPath = join(directory, "limit-holds.json");
  const now = Date.now();
  const until = now + 10 * 60_000;
  const holds = `{"custom-codex":{"until":${until},"heldAt":${now},"privateNote":"hidden"},"custom-go":{"until":${until}},"expired":{"until":${now - 1}},"bad":{"until":"future"},"removed":{"until":${until},"guessed":true},"10":{"until":${until}},"2":{"until":${until}}}`;
  const instances = {
    "custom-codex": { driver: "codex", displayName: " Custom Codex " },
    "custom-go": { driver: "opencodeGo" },
  };
  let rust;
  let upstream;
  let rustSession;
  let nodeSession;
  t.after(async () => {
    nodeSession?.shutdown();
    rustSession?.shutdown();
    await Promise.all([upstream?.close(), waitForExit(rust?.child, { signal: "SIGTERM" })]);
    await removeTempDir(directory);
  });
  await writeFile(join(directory, "environment-id"), randomUUID());
  await writeFile(join(directory, "config.json"), JSON.stringify({ instances }));
  await writeFile(holdsPath, holds, { mode: 0o600 });
  upstream = await launchVerificationServer({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_TEST_DESKTOP_COMPANION_TOKEN: companionToken,
  }, t.signal, undefined, undefined, undefined, undefined, [], undefined, undefined, (config, target) => {
    copyFileSync(holdsPath, join(target, "limit-holds.json"));
    config.instances = instances;
  });
  const nodePhone = await pairReferencePhone(t, upstream.info.url, companionToken);
  nodeSession = await nodePhone.connect(nodePhone.token);
  const { stdout: seeded } = await promisify(execFile)(process.execPath, [companionSeed, "seed-local"], {
    env: { HOME: directory, OMB_COMPANION_DIR: companionDir }, timeout: 10_000,
  });
  const direct = JSON.parse(seeded);
  rust = await startDefaultRust(t, {
    OMB_DESKTOP_PARENT: "1", OMB_DATA_DIR: directory, OMB_COMPANION_DIR: companionDir,
    OMB_COMPANION_NAME: "Default Rust",
  }, owner);
  const invitation = await fetch(rust.url + "/api/companion/pairing", {
    method: "POST", headers: { "x-openmausbot-desktop-owner": owner }, signal: t.signal,
  });
  assert.equal(invitation.status, 201);
  const { endpoints } = await invitation.json();
  const remoteStatic = parseDescriptor({ v: 1, k: direct.key }).transportKey;
  rustSession = await dial({
    url: new URL("/v1/e2e", endpoints[0].url.replace(/^http:/, "ws:")).href,
    remoteStatic, transportByte: TRANSPORT_DIRECT,
    psk: psk(credentialHash(direct.token), keyId(remoteStatic)), app: "OpenMausBot",
  });

  const path = "/api/limit-resets";
  const [expected, actual] = await Promise.all([
    http(nodeSession, "GET", path, { token: nodePhone.token }),
    http(rustSession, "GET", path, { token: direct.token }),
  ]);
  assert.equal(expected.status, 200, expected.body.toString());
  assert.equal(actual.status, 200, actual.body.toString());
  assert.equal(actual.headers["cache-control"], expected.headers["cache-control"]);
  const expectedReport = json(expected);
  const report = json(actual);
  assert.ok(expectedReport.checkedAt > 0, "Node attempts provider refresh on first request");
  assert.equal(report.checkedAt, 0, "a restored report has no fresh provider reading");
  assert.deepEqual(report.engines, expectedReport.engines);
  assert.deepEqual(report.engines.map((row) => row.engine), ["2", "10", "custom-codex", "custom-go", "removed"]);
  assert.equal(report.engines[2].name, "Custom Codex");
  assert.equal(report.engines[2].resetsAt, until);
  assert.equal(report.engines[3].name, "OpenCode");
  assert.equal(report.engines[4].resetsAt, null);
  assert.doesNotMatch(actual.body.toString(), /privateNote|hidden|heldAt/);
  assert.equal((await http(rustSession, "GET", path)).status, 401);
  assert.equal((await http(rustSession, "GET", path, { token: direct.token, headers: {
    Origin: "https://example.invalid",
  } })).status, 403);
  const [expectedWrite, actualWrite] = await Promise.all([
    http(nodeSession, "POST", path, { token: nodePhone.token }),
    http(rustSession, "POST", path, { token: direct.token }),
  ]);
  assert.equal(actualWrite.status, expectedWrite.status);
  assert.ok([403, 404].includes(actualWrite.status));
  assert.equal(await readFile(holdsPath, "utf8"), holds);
});
