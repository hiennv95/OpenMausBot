// Work that arrives with files over a link this place asked for: the place that answers sends the hand-off frame, and this
// place gets the files from it before the turn starts. A scripted acceptor stands in for the far place, the same for pinned
// Node and for Rust as the one that asks. Run through verification/with-upstream.mjs.
import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { readFile, readdir } from "node:fs/promises";
import { createServer } from "node:http";
import { join } from "node:path";
import test from "node:test";
import { HANDOFF, HELLO, grant, jsonHeaders, request, startPlace, waitFor } from "./handoff-run-rig.mjs";

const SKIP = process.platform === "win32";
const FAR = { id: "fake-far-place", name: "Far" };
const CSV = Buffer.from("name,total\nana,3\nbo,4\n");

/** A far place that answers like the one a computer asks: who it is, what it holds, and the files it kept for a hand-off. */
async function acceptor(files, held = null) {
  const calls = [];
  const sent = [];
  let waiting = null;
  let seq = 0;
  const wake = () => { waiting?.(); waiting = null; };
  const server = createServer(async (req, res) => {
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    let body = null;
    try { body = chunks.length ? JSON.parse(Buffer.concat(chunks).toString()) : null; } catch { /* not JSON */ }
    const call = { method: req.method, path: req.url, headers: req.headers, body };
    calls.push(call);
    const reply = (status, answer, headers = {}) => { res.writeHead(status, { "content-type": "application/json", ...headers }); res.end(Buffer.isBuffer(answer) ? answer : JSON.stringify(answer)); };
    if (req.url.startsWith("/.well-known/openmausbot/environment")) return reply(200, { environmentId: FAR.id });
    if (req.url.startsWith("/api/bot-link/file")) {
      const index = Number(new URL(req.url, "http://x").searchParams.get("index"));
      const file = files[index];
      await held;
      return file ? reply(200, file, { "content-type": "application/octet-stream" }) : reply(404, { error: "that file is no longer kept" });
    }
    if (req.url === "/api/bot-link/sync") {
      if (!sent.length) await new Promise((resolve) => { waiting = resolve; setTimeout(resolve, 2_000); });
      const ack = body?.ack ?? 0;
      const frames = sent.filter((one) => one.seq > ack);
      return reply(200, { session: "s1", frames }, { "x-omb-bot-link": "3" });
    }
    return reply(404, { error: "no" });
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  return {
    url: `http://127.0.0.1:${server.address().port}`,
    calls,
    send: (frame) => { sent.push({ seq: ++seq, frame }); wake(); },
    forget: () => { sent.length = 0; },
    frames: () => calls.filter((call) => call.path === "/api/bot-link/sync").flatMap((call) => call.body?.frames ?? []),
    files: () => calls.filter((call) => call.path.startsWith("/api/bot-link/file")),
    close: () => new Promise((resolve) => { server.closeAllConnections(); server.close(resolve); }),
  };
}

const prompts = async (place) => (await readFile(join(place.root, "prompts.jsonl"), "utf8").catch(() => "")).split("\n").filter(Boolean);

for (const format of [2, 3]) {
  test(`work that comes with files over a link this place asked for gets them and runs, as pinned Node does, on format ${format}`, { skip: SKIP, timeout: 600_000 }, async (t) => {
    const places = await Promise.all([startPlace("node", format), startPlace("rust", format)]);
    const fars = await Promise.all(places.map(() => acceptor([CSV])));
    t.after(() => Promise.all([...places.map((place) => place.close()), ...fars.map((far) => far.close())]));
    const seen = [];
    for (const [index, place] of places.entries()) {
      const far = fars[index];
      if (place.kind === "rust") await grant(place, [FAR.id]);
      const linked = await request(place.url, "/api/bot-link", { method: "PUT", headers: jsonHeaders(place.desk), body: JSON.stringify({ on: true, kind: "computer", origin: far.url, token: `fake-${randomBytes(16).toString("hex")}`, name: "Desk", peer: FAR, environmentId: FAR.id }) });
      assert.equal(linked.status, 200, JSON.stringify(linked.body));
      await waitFor(() => far.frames().some((frame) => frame.t === "hello"), 30_000);
      far.send(HELLO(FAR));
      far.send(HANDOFF("sheet", place.bot("walk"), { files: [{ name: "sales.csv", mime: "text/csv", kind: "file", bytes: CSV.length }] }));
      await waitFor(() => far.frames().some((frame) => frame.t === "result" && frame.id === "sheet"), 60_000);
      const result = far.frames().find((frame) => frame.t === "result" && frame.id === "sheet");
      seen.push({
        result: { ok: result.ok, outcome: result.outcome, text: result.text },
        asked: far.files().map((call) => ({ method: call.method, path: call.path, authorized: call.headers.authorization.startsWith("Bearer fake-"), origin: call.headers.origin === far.url })),
        turns: (await prompts(place)).length,
        named: (await prompts(place)).some((line) => line.includes("sales.csv")),
      });
    }
    assert.deepEqual(seen[1], seen[0]);
    assert.deepEqual(seen[1].result, { ok: true, outcome: "done", text: "Counted 42 orders." });
    assert.equal(seen[1].asked.length, 1);
    assert.equal(seen[1].named, true);
  });

  test(`work that is stopped, or whose link is turned off, while its files are still on the way never starts, on format ${format}`, { skip: SKIP, timeout: 600_000 }, async (t) => {
    const work = (id, place) => HANDOFF(id, place.bot("walk"), { files: [{ name: "sales.csv", mime: "text/csv", kind: "file", bytes: CSV.length }] });
    const link = (place, far) => request(place.url, "/api/bot-link", { method: "PUT", headers: jsonHeaders(place.desk), body: JSON.stringify({ on: true, kind: "computer", origin: far.url, token: `fake-${randomBytes(16).toString("hex")}`, name: "Desk", peer: FAR, environmentId: FAR.id }) });
    const seen = [];
    for (const kind of ["node", "rust"]) {
      let release;
      const held = new Promise((resolve) => { release = resolve; });
      const place = await startPlace(kind, format);
      const far = await acceptor([CSV], held);
      t.after(() => Promise.all([place.close(), far.close()]));
      if (kind === "rust") await grant(place, [FAR.id]);
      assert.equal((await link(place, far)).status, 200);
      await waitFor(() => far.frames().some((frame) => frame.t === "hello"), 30_000);
      far.send(HELLO(FAR));
      far.send(work("stopped", place));
      await waitFor(() => far.files().length === 1, 30_000);
      far.send({ t: "cancel", id: "stopped" });
      await waitFor(() => far.frames().some((frame) => frame.t === "result" && frame.id === "stopped"), 30_000);
      const told = far.frames().find((frame) => frame.t === "result" && frame.id === "stopped");
      if (kind === "rust") {
        far.send(work("cut", place));
        await waitFor(() => far.files().some((call) => call.path.includes("id=cut&")), 30_000);
        far.forget();
        assert.equal((await request(place.url, "/api/bot-link", { method: "PUT", headers: jsonHeaders(place.desk), body: JSON.stringify({ on: false }) })).status, 200);
        assert.equal((await link(place, far)).status, 200);
      }
      release();
      if (kind === "rust") far.send(HELLO(FAR));
      far.send(work("next", place));
      await waitFor(() => far.frames().some((frame) => frame.t === "result" && frame.id === "next"), 60_000);
      seen.push({ told: { ok: told.ok, outcome: told.outcome, text: told.text }, turns: (await prompts(place)).length });
      if (kind === "rust") assert.deepEqual(far.frames().filter((frame) => frame.t === "result" && frame.id === "cut"), []);
      if (kind === "rust") await waitFor(async () => (await readdir(join(place.root, "bot-link-files")).catch(() => [])).length <= 1, 10_000);
    }
    assert.deepEqual(seen[1], seen[0]);
    assert.equal(seen[1].turns, 1, "only the work sent afterwards ran");
  });

  test(`a file that the far place does not hold, holds at another size, or is over the limit, leaves the work refused and nothing started, on format ${format}`, { skip: SKIP, timeout: 600_000 }, async (t) => {
    const rust = await startPlace("rust", format);
    const far = await acceptor([Buffer.from("short")]);
    t.after(() => Promise.all([rust.close(), far.close()]));
    await grant(rust, [FAR.id]);
    const linked = await request(rust.url, "/api/bot-link", { method: "PUT", headers: jsonHeaders(rust.desk), body: JSON.stringify({ on: true, kind: "computer", origin: far.url, token: `fake-${randomBytes(16).toString("hex")}`, name: "Desk", peer: FAR, environmentId: FAR.id }) });
    assert.equal(linked.status, 200, JSON.stringify(linked.body));
    await waitFor(() => far.frames().some((frame) => frame.t === "hello"), 30_000);
    far.send(HELLO(FAR));
    const named = (name, bytes) => ({ name, mime: "text/csv", kind: "file", bytes });
    far.send(HANDOFF("size", rust.bot("walk"), { files: [named("a.csv", 99)] }));
    far.send(HANDOFF("none", rust.bot("walk"), { files: [named("a.csv", 5), named("b.csv", 5)] }));
    far.send(HANDOFF("larger", rust.bot("walk"), { files: [named("a.csv", 3)] }));
    far.send(HANDOFF("over", rust.bot("walk"), { files: [named("a.csv", 100 * 1024 * 1024 + 1)] }));
    for (const id of ["size", "none", "larger", "over"]) {
      await waitFor(() => far.frames().some((frame) => frame.t === "result" && frame.id === id), 60_000);
      const told = far.frames().find((frame) => frame.t === "result" && frame.id === id);
      assert.deepEqual({ ok: told.ok }, { ok: false });
      assert.match(told.text, /not all here/);
    }
    assert.equal((await prompts(rust)).length, 0);
    assert.equal(far.files().some((call) => call.path.includes("id=over&")), false, "a file over the limit is not asked for");
    assert.deepEqual(await readdir(join(rust.root, "bot-link-files")), [], "the bytes of refused work are not kept");
  });
}
