// Themes, usage numbers and usage caps on the Rust binary against pinned Node, over seeded workspaces of format 2 and 3:
// the same answers, the same `theme` frames live and on a resumed stream, and the same reads after Rust restarts.
import assert from "node:assert/strict";
import { mkdir, writeFile } from "node:fs/promises";
import { join } from "node:path";
import test from "node:test";
import { jsonHeaders, request, startPlace } from "./handoff-run-rig.mjs";

const today = new Date().toISOString().slice(0, 10);
const month = today.slice(0, 7);
const ledger = () => [
  { at: `${today}T00:00:01.000Z`, botId: "bot-x", botName: "Ledger bot", threadId: "t-1", instanceId: "unconfigured", driverKind: "claude", model: "sonnet", input: 1200, output: 300, cachedInput: 200, costUsd: 0.4, billing: "metered", trigger: { kind: "owner" } },
  { at: `${today}T00:00:02.000Z`, botId: "bot-y", botName: "", threadId: "t-2", instanceId: "unconfigured", driverKind: "codex", model: "gpt-5", input: 50, output: 10, costUsd: null, trigger: { kind: "routine", label: "Daily" } },
  { at: `${month}-01T00:00:00.000Z`, botId: "bot-x", botName: "Ledger bot", threadId: "t-1", instanceId: "unconfigured", driverKind: "claude", model: "haiku", input: 10, output: 5, costUsd: 0.01, billing: "subscription", trigger: { kind: "user", email: "someone@example.test" } },
].map((row) => JSON.stringify(row)).join("\n") + "\n";

const ocean = { name: "Ocean", canvas: "#0a2540", accent: "#00d4ff", css: "[data-look=\"chat\"] { border-radius: 12px }" };
const masked = (value) => JSON.parse(JSON.stringify(value, (key, inner) => (key === "at" && typeof inner === "string" ? "<time>" : inner)));

function openEvents(place, cursor) {
  const controller = new AbortController();
  const frames = [];
  const waiters = [];
  const ready = fetch(place.url + "/api/events", { headers: { ...place.desk, ...(cursor ? { "last-event-id": cursor } : {}) }, signal: controller.signal }).then(async (response) => {
    assert.equal(response.status, 200);
    const decoder = new TextDecoder();
    let buffer = "";
    (async () => {
      try {
        for await (const chunk of response.body) {
          buffer += decoder.decode(chunk, { stream: true });
          let end;
          while ((end = buffer.indexOf("\n\n")) >= 0) {
            const data = buffer.slice(0, end).split("\n").find((line) => line.startsWith("data: "));
            buffer = buffer.slice(end + 2);
            if (!data) continue;
            frames.push(JSON.parse(data.slice(6)));
            for (const waiter of [...waiters]) waiter();
          }
        }
      } catch { /* closed by the test */ }
    })();
  });
  const until = async (match, ms = 10_000) => {
    await ready;
    const deadline = Date.now() + ms;
    while (!frames.some(match)) {
      if (Date.now() > deadline) throw new Error(`no matching frame in ${JSON.stringify(frames.map((frame) => frame.kind))}`);
      await new Promise((resolve) => { waiters.push(resolve); setTimeout(resolve, 100); });
      waiters.length = 0;
    }
    return frames.find(match);
  };
  return { frames, until, close: () => controller.abort() };
}

const themeFrames = (frames) => frames.filter((frame) => frame.kind === "theme").map(({ seq: _seq, ...frame }) => frame);

async function reads(place) {
  const get = (path) => request(place.url, path, { headers: place.desk });
  const out = {};
  for (const path of ["/api/themes", "/api/themes/active", "/api/themes/history", "/api/themes/ocean/export", "/api/themes/pic/export", "/api/brand", "/api/usage/caps",
    `/api/usage?from=${month}-01&to=${today}&groupBy=bot&splitBy=model`, `/api/usage?from=${month}-01&to=${today}&groupBy=user`,
    `/api/usage/insights?from=${month}-01&to=${today}&tz=UTC`, `/api/usage/insights?from=${today}&to=${today}&tz=Asia/Ho_Chi_Minh`,
    `/api/usage.csv?from=${month}-01&to=${today}`]) out[path] = masked(await get(path));
  const brand = out["/api/brand"].body;
  out["/api/brand"] = JSON.parse(JSON.stringify(out["/api/brand"]).replaceAll(JSON.stringify(brand.file).slice(1, -1), "<file>"));
  return out;
}

async function play(kind, format) {
  const place = await startPlace(kind, format, {
    names: ["walk"],
    prepare: async (root) => {
      await mkdir(join(root, "usage"), { recursive: true });
      await writeFile(join(root, "usage", `${month}.jsonl`), ledger());
      await writeFile(join(root, "brand.json"), JSON.stringify({ name: "Acme", accent: "#C2510A" }));
    },
  });
  try {
    if (kind === "node") {
      await mkdir(join(place.dir, "usage"), { recursive: true });
      await writeFile(join(place.dir, "usage", `${month}.jsonl`), ledger());
      await writeFile(join(place.dir, "brand.json"), JSON.stringify({ name: "Acme", accent: "#C2510A" }));
    }
    const send = (method, path, body) => request(place.url, path, { method, headers: jsonHeaders(place.desk), body: JSON.stringify(body) });
    const live = openEvents(place);
    const hello = await live.until((frame) => frame.kind === "hello");
    const answers = [];
    answers.push(await send("PUT", "/api/themes/ocean", { theme: ocean }));
    answers.push(await send("PUT", "/api/themes/active", { id: "ocean", skin: "dusk" }));
    answers.push(await send("PUT", "/api/themes/ocean", { theme: { ...ocean, accent: "#ff8800" } }));
    answers.push(await send("PUT", "/api/usage/caps", { stops: "everything", server: { dailyTokens: 1000, monthlyUsd: 0.2 } }));
    answers.push(await send("PUT", "/api/usage/caps", { server: { dailyUsd: -1 } }));
    const png = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 7, 7]).toString("base64");
    answers.push(await send("POST", "/api/themes/import", { mausbotTheme: 1, id: "pic", theme: { name: "Pic" }, assets: { "bg.png": `data:image/png;base64,${png}` } }));
    const file = async (method, extra = {}) => {
      const response = await fetch(place.url + "/api/theme-assets/pic/bg.png", { method, headers: { ...place.desk, ...extra }, signal: AbortSignal.timeout(10_000) });
      const kept = Object.fromEntries(["content-type", "content-length", "cache-control", "x-content-type-options", "content-security-policy", "cross-origin-resource-policy"].map((name) => [name, response.headers.get(name)]));
      return { status: response.status, headers: kept, etag: response.headers.get("etag"), body: Buffer.from(await response.arrayBuffer()).toString("base64") };
    };
    const served = await file("GET");
    const head = await file("HEAD");
    const again = await file("GET", { "if-none-match": served.etag });
    answers.push({ served: { ...served, etag: Boolean(served.etag) }, head: { ...head, etag: head.etag === served.etag }, again: again.status });
    await live.until((frame) => frame.kind === "theme" && !frame.skin);
    live.close();
    const resumed = openEvents(place, hello.cursor);
    await resumed.until((frame) => frame.kind === "theme" && !frame.skin);
    resumed.close();
    const before = await reads(place);
    let after = null;
    if (kind === "rust") {
      await place.stopRust();
      await place.startRust();
      after = await reads(place);
    }
    return { answers: masked(answers), live: themeFrames(live.frames), resumed: themeFrames(resumed.frames), before, after };
  } finally {
    await place.close();
  }
}

for (const format of [2, 3]) {
  test(`themes and usage answer like pinned Node, live, resumed and after a restart, on format ${format}`, { timeout: 240_000 }, async () => {
    const [node, rust] = await Promise.all([play("node", format), play("rust", format)]);
    assert.deepEqual(node.live, [{ kind: "theme", skin: "dusk" }, { kind: "theme" }]);
    assert.deepEqual(rust.answers, node.answers);
    assert.deepEqual(rust.live, node.live);
    assert.deepEqual(rust.resumed, node.resumed);
    assert.deepEqual(rust.before, node.before);
    assert.deepEqual(rust.after, node.before);
  });
}
