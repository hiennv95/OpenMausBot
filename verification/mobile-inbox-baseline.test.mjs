import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { writeFileSync } from "node:fs";
import { readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { http, json, waitFor } from "../companion/test/e2e/rig.ts";
import { pairReferencePhone } from "./fixtures/mobile-direct.mjs";
import { launchVerificationServer } from "./upstream-source.mjs";

test("pinned Companion inbox exposes durable owner news and actionable asks", { timeout: 60_000 }, async (t) => {
  const owner = randomBytes(32).toString("base64url");
  const companionToken = randomBytes(32).toString("base64url");
  const guest = {
    id: "guest-line", botId: "guest-bot", threadId: "guest-thread", guest: "guest",
    kind: "notice", from: "Guest Bot", text: "Private guest notice", at: Date.now(),
  };
  const server = await launchVerificationServer({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner,
    OMB_TEST_DESKTOP_COMPANION_TOKEN: companionToken,
  }, t.signal, undefined, undefined, undefined, { scripted: true }, [], undefined, undefined, (_, directory) => {
    writeFileSync(join(directory, "place-inbox.json"), JSON.stringify({ version: 1, lines: [guest], seenAsks: [] }), { mode: 0o600 });
  });
  t.after(() => server.close());
  const dataPath = join(server.info.dataDir, "place-inbox.json");
  const request = async (path, status, body, method = body === undefined ? "GET" : "POST") => {
    const response = await fetch(server.info.url + path, {
      method,
      signal: t.signal,
      headers: {
        "x-openmausbot-desktop-owner": owner,
        origin: server.info.url,
        ...(body === undefined ? {} : { "content-type": "application/json" }),
      },
      ...(body !== undefined ? { body: JSON.stringify(body) } : {}),
    });
    const payload = await response.json();
    assert.equal(response.status, status, JSON.stringify(payload));
    return payload;
  };
  const { bot } = await request("/api/bots", 201, {
    name: "Inbox Bot", modelSelection: { instanceId: "claude", model: "claude-sonnet-5" },
  });
  const botPath = `/api/bots/${bot.id}`;
  const { task: news } = await request(`${botPath}/tasks`, 201, { title: "Background work" });
  const { task: ask } = await request(`${botPath}/tasks`, 201, { title: "Question" });
  await writeFile(join(server.info.dataDir, "room-plan.json"), JSON.stringify({
    [bot.id]: { script: [
      {
        key: "news", match: ["INBOX-NEWS"], reply: "Sent the news.",
        steps: [{ server: "agents", tool: "message_person", arguments: { message: "The report is ready." } }],
      },
      { key: "ask", match: ["INBOX-ASK"], reply: "NEEDS INPUT: Which page should I use?" },
    ] },
  }));
  const inbox = () => request("/api/inbox", 200);
  await request(`${botPath}/messages`, 202, { text: "INBOX-NEWS", threadId: news.threadId });
  await waitFor(async () => (await inbox()).rows.some((row) => row.kind === "message"));
  await request(`${botPath}/messages`, 202, { text: "INBOX-ASK", threadId: ask.threadId });
  await waitFor(async () => (await inbox()).rows.some((row) => row.kind === "ask" && row.origin?.threadId === ask.threadId));

  const phone = await pairReferencePhone(t, server.info.url, companionToken);
  const socket = await phone.connect(phone.token);
  assert.equal((await http(socket, "GET", "/api/inbox")).status, 401);
  const phoneRequest = async (method, path, status = 200) => {
    const response = await http(socket, method, path, { token: phone.token });
    assert.equal(response.status, status, response.body.toString());
    return json(response);
  };
  const phoneGet = (path) => phoneRequest("GET", path);
  const beforeReads = await readFile(dataPath, "utf8");
  const view = await inbox();
  assert.deepEqual(await phoneGet("/api/inbox"), view);
  assert.deepEqual(await phoneGet("/api/inbox/count"), { count: 2 });
  assert.deepEqual(await request("/api/inbox/count", 200), { count: 2 });
  assert.deepEqual({ ...view, rows: view.rows.map((row) => row.kind).sort() }, {
    botId: null, threadId: null, anchor: null, rows: ["ask", "message"],
  });
  const [message] = view.rows.filter((row) => row.kind === "message");
  const [question] = view.rows.filter((row) => row.kind === "ask");
  assert.deepEqual(message, {
    id: message.id, kind: "message", tab: "info", from: { name: bot.name, botId: bot.id },
    origin: { botId: bot.id, threadId: news.threadId, title: "Background work", messageId: message.id },
    text: "The report is ready.", at: message.at, unread: true, replies: true,
  });
  assert.equal(question.tab, "needs-you");
  assert.equal(question.unread, true);
  assert.equal(question.origin.threadId, ask.threadId);
  assert.equal(question.card.title, "Your bot has a question");
  assert.equal(question.text, "Which page should I use?");
  assert.deepEqual(JSON.parse(beforeReads).lines.map((line) => line.id), [guest.id, message.id]);
  assert.equal(await readFile(dataPath, "utf8"), beforeReads);

  await request(`/api/inbox/${message.id}/read`, 200, {});
  const marked = await request(`/api/inbox/${question.id}/read`, 200, {});
  assert.deepEqual(await phoneGet("/api/inbox"), marked);
  assert.deepEqual(await phoneGet("/api/inbox/count"), { count: 1 });
  assert.deepEqual(marked.rows.map(({ tab, unread }) => [tab, unread]).sort(), [["info", false], ["needs-you", false]]);
  const saved = JSON.parse(await readFile(dataPath, "utf8"));
  assert.equal(saved.lines.find((line) => line.id === message.id).seen, true);
  assert.deepEqual(saved.seenAsks, [question.id]);

  await phoneRequest("POST", `/api/inbox/${guest.id}/read`, 404);
  await phoneRequest("POST", `/api/inbox/${question.id}/done`, 409);
  assert.deepEqual(JSON.parse(await readFile(dataPath, "utf8")), saved);
  await phoneRequest("POST", `/api/inbox/${message.id}/unread`);
  await phoneRequest("POST", `/api/inbox/${question.id}/unread`);
  assert.deepEqual(await phoneGet("/api/inbox/count"), { count: 2 });
  assert.deepEqual(await phoneRequest("POST", "/api/inbox/read-all"), marked);
  await phoneRequest("POST", `/api/inbox/${message.id}/done`);
  const finished = await inbox();
  assert.equal(finished.rows.find((row) => row.id === message.id).tab, "done");
  assert.equal(finished.rows.find((row) => row.id === question.id).tab, "needs-you");
  assert.deepEqual(await phoneGet("/api/inbox"), finished);
  assert.deepEqual(await phoneGet("/api/inbox/count"), { count: 1 });
});
