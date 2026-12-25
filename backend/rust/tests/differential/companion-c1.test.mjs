import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";
import { http, json } from "../../../../companion/test/e2e/rig.ts";
import {
  call, collect, deltaText, isCompleted, isDelta, JSON_HEADERS, openEvents, openRequest, rig, SNAPSHOT, startTurn, TOPOLOGIES, within,
} from "./companion-rig.mjs";

const skip = process.platform === "win32";
const turnCompleted = (thread) => (frame) => frame.kind === "runtime" && frame.event.type === "turn.completed" && frame.event.threadId === thread;

test("a phone paired before encryption moves to the encrypted connection and is never served plainly again", {
  skip, timeout: 180_000,
}, async (t) => {
  const results = {};
  for (const topology of TOPOLOGIES) {
    const r = await rig(t, topology, { reply: "Unused reply.", cadence: "8:100", legacy: true });
    let old;
    let marked;
    let plainGet = null;
    if (r.phone) {
      old = r.devices[0];
      marked = async () => Boolean((await (await r.phone.control("/state")).json()).devices.find(({ id }) => id === old.id)?.e2eAt);
      plainGet = async (path) => {
        const response = await fetch(r.phone.plain + path, {
          headers: { authorization: `Bearer ${old.token}` }, signal: AbortSignal.timeout(5_000),
        });
        const text = await response.text();
        return { status: response.status, body: path === SNAPSHOT && response.status === 200 ? "snapshot" : text ? JSON.parse(text) : null };
      };
    } else {
      old = { token: r.seeded.token, id: r.seeded.device };
      marked = async () => Boolean(JSON.parse(await readFile(join(r.companionDir, "devices.json"), "utf8"))
        .devices.find(({ id }) => id === old.id)?.e2eAt);
    }
    const markedBefore = await marked();
    const plainBefore = plainGet && await plainGet(SNAPSHOT);
    const session = await r.connect(old.token);
    const snapshot = await http(session, "GET", SNAPSHOT, { token: old.token });
    const endpoints = await http(session, "GET", "/api/companion/endpoints", { token: old.token });
    session.shutdown();
    await waitFor(marked, 3_000);
    const again = await r.connect(old.token);
    const reconnected = await http(again, "GET", SNAPSHOT, { token: old.token });
    again.shutdown();
    results[topology] = {
      markedBefore, encrypted: snapshot.status, endpoints: endpoints.status, ratcheted: true, reconnected: reconnected.status,
      ...(plainGet ? { plain: { before: plainBefore, after: await plainGet(SNAPSHOT), health: (await plainGet("/api/health")).status } } : {}),
    };
    t.diagnostic(JSON.stringify({ topology, ...results[topology] }));
  }
  assert.deepEqual(results.T1, {
    markedBefore: false, encrypted: 200, endpoints: 200, ratcheted: true, reconnected: 200,
    plain: { before: { status: 200, body: "snapshot" }, after: { status: 426, body: { error: "update_app" } }, health: 200 },
  });
  assert.deepEqual(results.T2, results.T1);
  const { plain: _plain, ...encryptedOnly } = results.T1;
  assert.deepEqual(results.T3, encryptedOnly);
});

test("a slowly uploaded message is accepted, and one still uploading when its phone is revoked is never saved", {
  skip, timeout: 180_000,
}, async (t) => {
  const results = {};
  const slowText = "Typed slowly over a poor network.";
  const cutText = "This message never finishes uploading.";
  for (const topology of TOPOLOGIES) {
    const r = await rig(t, topology, { reply: "Slow body reply.", cadence: "8:20" });
    const [a, b] = r.devices;
    const path = `/api/bots/${r.bot}/messages`;
    const sessionB = await r.connect(b.token);
    const body = Buffer.from(JSON.stringify({ threadId: r.thread, text: slowText, sendId: randomUUID() }));
    const slow = openRequest(sessionB, b.token, "POST", path, body.length);
    const size = Math.ceil(body.length / 4);
    for (let offset = 0; offset < body.length; offset += size) {
      slow.req.write(body.subarray(offset, offset + size));
      await delay(400);
    }
    slow.req.end();
    const accepted = await within(slow.result, "the slow message being answered", 10_000);
    await r.desktop.until(turnCompleted(r.thread), 20_000);

    const sessionA = await r.connect(a.token);
    const cut = Buffer.from(JSON.stringify({ threadId: r.thread, text: cutText, sendId: randomUUID() }));
    const pending = openRequest(sessionA, a.token, "POST", path, cut.length);
    pending.req.write(cut.subarray(0, Math.floor(cut.length / 2)));
    await delay(500);
    await r.revoke(a.id);
    const closeCode = await within(sessionA.closed, "the revoked session closing");
    const answer = await within(pending.result, "the cut request ending");
    await delay(1_000);
    const history = await call(r.api, "GET", `/api/threads/${r.thread}/messages`);
    results[topology] = {
      accepted: { status: accepted?.status, text: accepted?.status === 202 ? JSON.parse(accepted.body).message?.text : accepted?.body },
      savedSlow: history.body.messages.filter((row) => row.text === slowText).length,
      closeCode,
      cutAnswer: answer === null ? "none" : answer.status,
      savedCut: history.body.messages.filter((row) => row.text === cutText).length,
      otherStillServed: (await http(sessionB, "GET", SNAPSHOT, { token: b.token })).status,
    };
    t.diagnostic(JSON.stringify({ topology, ...results[topology] }));
    sessionB.shutdown();
  }
  assert.deepEqual(results.T1, {
    accepted: { status: 202, text: slowText }, savedSlow: 1, closeCode: 4001, cutAnswer: "none", savedCut: 0, otherStillServed: 200,
  });
  assert.deepEqual(results.T2, results.T1);
  assert.deepEqual(results.T3, results.T1);
});

// Node: the encrypted origin destroys a stream whose headers are incomplete after 30 s (companion/src/e2e/origin.ts),
// and the Companion proxy answers 504 when the harness sends no response headers within 30 s of the request starting,
// body upload included (companion/src/proxy.ts HEADERS_TIMEOUT_MS). T2 shares T1's Companion, so it is not repeated.
test("an encrypted stream stalled in its headers or its body ends as pinned Node ends it", {
  skip, timeout: 150_000,
}, async (t) => {
  const outcomes = await Promise.all(["T1", "T3"].map(async (topology) => {
    const r = await rig(t, topology, { reply: "Unused reply.", cadence: "8:100" });
    const [a] = r.devices;
    const session = await r.connect(a.token);
    t.after(() => session.shutdown());
    const started = Date.now();
    const watch = (stream) => {
      const seen = { bytes: "", closedAfter: null };
      stream.setEncoding("utf8");
      stream.on("data", (chunk) => { seen.bytes += chunk; });
      const mark = () => { seen.closedAfter ??= Date.now() - started; };
      stream.on("end", mark);
      stream.on("close", mark);
      stream.on("error", () => {});
      return seen;
    };
    const headerStream = session.openStream();
    const headers = watch(headerStream);
    headerStream.write(`POST /api/bots/${r.bot}/messages HTTP/1.1\r\nHost: companion\r\nAuthorization: Bearer ${a.token}\r\n`);
    const bodyStream = session.openStream();
    const body = watch(bodyStream);
    bodyStream.write([
      `POST /api/bots/${r.bot}/messages HTTP/1.1`, "Host: companion", `Authorization: Bearer ${a.token}`,
      "Content-Type: application/json", "Content-Length: 1000", "", `{"threadId":"${r.thread}",`,
    ].join("\r\n"));
    await waitFor(async () => headers.closedAfter !== null, 50_000);
    await waitFor(async () => body.bytes.includes("\r\n\r\n") || body.closedAfter !== null || Date.now() - started > 40_000, 45_000);
    const health = await http(session, "GET", "/api/health");
    const statusLine = (seen) => seen.bytes.split("\r\n")[0];
    const bodyJson = body.bytes.includes("\r\n\r\n") ? body.bytes.slice(body.bytes.indexOf("\r\n\r\n") + 4) : "";
    const result = {
      headersClosedInWindow: headers.closedAfter >= 25_000 && headers.closedAfter <= 45_000,
      headersAnswer: statusLine(headers),
      bodyAnswer: statusLine(body),
      bodyAnsweredInWindow: body.bytes.length > 0 && Date.now() - started <= 45_000,
      bodyError: bodyJson ? JSON.parse(bodyJson.slice(bodyJson.indexOf("{"), bodyJson.lastIndexOf("}") + 1)).error : null,
      sessionAlive: health.status,
    };
    t.diagnostic(JSON.stringify({ topology, headersClosedAfter: headers.closedAfter, bodyClosedAfter: body.closedAfter, ...result }));
    headerStream.destroy();
    bodyStream.destroy();
    return result;
  }));
  assert.deepEqual(outcomes[0], {
    headersClosedInWindow: true, headersAnswer: "", bodyAnswer: "HTTP/1.1 504 Gateway Timeout", bodyAnsweredInWindow: true,
    bodyError: "OpenMausBot did not respond", sessionAlive: 200,
  });
  assert.deepEqual(outcomes[1], outcomes[0]);
});

const TASK_FIELDS = ["title", "pinned", "snoozedUntil", "archivedAt", "link", "unread"];
const taskShape = (task) => task && Object.fromEntries(TASK_FIELDS.filter((key) => key in task).map((key) => [key, task[key]]));

test("a phone marks a conversation read and edits it while its reply streams, like pinned Node", {
  skip, timeout: 240_000,
}, async (t) => {
  const reply = "Each piece of this reply arrives while the phone edits the conversation. ".repeat(7).trim();
  const results = {};
  for (const topology of TOPOLOGIES) {
    const r = await rig(t, topology, { reply, cadence: "8:100" });
    const [a, b] = r.devices;
    const sessionA = await r.connect(a.token);
    const sessionB = await r.connect(b.token);
    const snapshot = await http(sessionA, "GET", SNAPSHOT, { token: a.token });
    assert.equal(snapshot.status, 200, snapshot.body.toString());
    const stream = await openEvents(sessionA, a.token, json(snapshot).cursor);
    t.after(() => stream.req.destroy());
    const phoneA = collect(stream.response);
    const phone = async (method, path, body) => {
      const response = await http(sessionB, method, path, {
        token: b.token, headers: JSON_HEADERS, ...(body !== undefined ? { body: JSON.stringify(body) } : {}),
      });
      const text = response.body.toString();
      return { status: response.status, body: text ? JSON.parse(text) : null };
    };

    await startTurn(r, sessionB, b.token, "Stream while I tidy this conversation.");
    await waitFor(async () => phoneA.seen.filter(isDelta).length >= 2, 10_000);
    const read = await phone("POST", `/api/bots/${r.bot}/read`, { threadId: r.thread, reason: "seen" });
    const edits = [];
    const taskPath = `/api/bots/${r.bot}/tasks/${r.thread}`;
    for (const body of [
      { title: "Renamed while streaming" }, { pinned: true }, { snoozedUntil: 0 }, { snoozedUntil: null },
      { archivedAt: 1767225600000 }, { archivedAt: null }, { link: "https://example.invalid/c1" }, { link: null },
      { title: 5 }, { pinned: "yes" },
    ]) {
      const response = await phone("PATCH", taskPath, body);
      edits.push({ body, status: response.status, error: response.body?.error, task: taskShape(response.body?.task) });
    }
    const deltasAtEdits = phoneA.seen.filter(isDelta).length;
    const completed = await r.desktop.until(turnCompleted(r.thread), 30_000);
    await waitFor(async () => phoneA.seen.some(isCompleted), 10_000);
    const after = await phone("GET", SNAPSHOT);
    const history = await call(r.api, "GET", `/api/threads/${r.thread}/messages`);
    results[topology] = {
      read: { status: read.status, unread: read.body?.bot?.tasks?.find(({ threadId }) => threadId === r.thread)?.unread },
      edits,
      streamedAfterEdits: phoneA.seen.filter(isDelta).length > deltasAtEdits,
      wholeReply: deltaText(phoneA.seen) === reply,
      turnOk: completed.event.ok,
      renameReachedStream: phoneA.seen.some(({ frame }) => frame.kind !== "runtime" && JSON.stringify(frame).includes("Renamed while streaming")),
      finalTask: taskShape(after.body.bots.find(({ id }) => id === r.bot).tasks.find(({ threadId }) => threadId === r.thread)),
      saved: history.body.messages.filter((row) => row.text === reply).length,
    };
    t.diagnostic(JSON.stringify({ topology, ...results[topology] }));
    sessionA.shutdown();
    sessionB.shutdown();
  }
  assert.equal(results.T1.read.status, 200);
  assert.equal(results.T1.wholeReply, true);
  assert.equal(results.T1.streamedAfterEdits, true);
  assert.equal(results.T1.saved, 1);
  assert.deepEqual(results.T2, results.T1);
  assert.deepEqual(results.T3, results.T1);
});
