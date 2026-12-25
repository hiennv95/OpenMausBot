import assert from "node:assert/strict";
import { once } from "node:events";
import { readdirSync } from "node:fs";
import net from "node:net";
import { join } from "node:path";
import { test } from "node:test";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";
import { openSse } from "../../../../server/testing/sse.ts";
import { connect, snapshotPath, stall, startPair } from "./event-stream-rig.mjs";

function firstDifference(left, right, path = "") {
  if (Object.is(left, right)) return null;
  if (left === null || right === null || typeof left !== "object" || typeof right !== "object") return `${path}: ${JSON.stringify(left)?.slice(0, 80)} against ${JSON.stringify(right)?.slice(0, 80)}`;
  for (const key of new Set([...Object.keys(left), ...Object.keys(right)])) {
    const found = firstDifference(left[key], right[key], `${path}.${key}`);
    if (found) return found;
  }
  return null;
}

test("reconnecting with Last-Event-ID or since resumes exactly as pinned Node does", { timeout: 120_000 }, async (t) => {
  const pair = await startPair(t);
  const cursors = new Map();
  for (const server of pair.servers) {
    const marks = [await server.cursor()];
    for (const name of ["First edit", "Second edit", "Third edit"]) {
      await server.edit(name);
      marks.push(await server.cursor());
    }
    cursors.set(server, marks);
  }
  const sequence = (cursor) => Number(cursor.split(":")[1]);
  const forms = [
    ["the cursor", (epoch, at) => `${epoch}:${at}`],
    ["a leading plus", (epoch, at) => `${epoch}:+${at}`],
    ["a leading zero", (epoch, at) => `${epoch}:0${at}`],
    ["a trailing point", (epoch, at) => `${epoch}:${at}.`],
    ["a zero fraction", (epoch, at) => `${epoch}:${at}.0`],
    ["an exponent", (epoch, at) => `${epoch}:${at}e0`],
    ["hexadecimal", (epoch, at) => `${epoch}:0x${at.toString(16)}`],
    ["upper-case hexadecimal", (epoch, at) => `${epoch}:0X${at.toString(16)}`],
    ["octal", (epoch, at) => `${epoch}:0o${at.toString(8)}`],
    ["binary", (epoch, at) => `${epoch}:0b${at.toString(2)}`],
    ["surrounding spaces", (epoch, at) => `${epoch}: ${at} `],
    ["a line terminator", (epoch, at) => `${epoch}:${at}\u2028`],
    ["a next-line character", (epoch, at) => `${epoch}:${at}\u0085`],
    ["a byte order mark", (epoch, at) => `${epoch}:\ufeff${at}`],
    ["a third part", (epoch, at) => `${epoch}:${at}:7`],
    ["a trailing comma", (epoch, at) => `${epoch}:${at},`],
    ["a thousands separator", (epoch, at) => `${epoch}:${at}_0`],
    ["a negative zero", (epoch) => `${epoch}:-0`, true],
    ["a negative", (epoch, at) => `${epoch}:-${at + 1}`],
    ["a fraction", (epoch, at) => `${epoch}:${at}.5`],
    ["infinity", (epoch) => `${epoch}:Infinity`],
    ["not a number", (epoch) => `${epoch}:nan`],
    ["nothing after the colon", (epoch) => `${epoch}:`, true],
    ["no colon", (epoch) => epoch],
    ["an empty cursor", () => ""],
    ["a number past the safe range", (epoch) => `${epoch}:9007199254740993`],
    ["the largest safe number", (epoch) => `${epoch}:9007199254740991`],
    ["a number ahead of the server", (epoch, at) => `${epoch}:${at + 10_000}`],
    ["another run's epoch", (_epoch, at) => `0123456789abcdef:${at}`],
  ];
  const cases = [];
  for (const [label, form, fromTheStart] of forms) {
    for (const mark of [0, 1, 3]) {
      cases.push({ label: `since=${label} at mark ${mark}`, fromTheStart, query: (epoch, at) => `&since=${encodeURIComponent(form(epoch, at[mark]))}`, header: () => ({}) });
      cases.push({ label: `Last-Event-ID=${label} at mark ${mark}`, fromTheStart, query: () => "", header: (epoch, at) => ({ "last-event-id": Buffer.from(form(epoch, at[mark]), "utf8").toString("latin1") }) });
    }
  }
  const seconds = (epoch, at) => ({
    "a header with the cursor beside a different since": { query: `&since=${epoch}:${at[1]}`, headers: { "last-event-id": `${epoch}:${at[2]}` } },
    "a foreign header beside a valid since": { query: `&since=${epoch}:${at[1]}`, headers: { "last-event-id": `other:${at[2]}` } },
    "an unparseable header beside a valid since": { query: `&since=${epoch}:${at[1]}`, headers: { "last-event-id": "garbage" } },
    "an ahead header beside a valid since": { query: `&since=${epoch}:${at[1]}`, headers: { "last-event-id": `${epoch}:${at[3] + 5}` } },
    "a valid header beside a foreign since": { query: `&since=other:${at[1]}`, headers: { "last-event-id": `${epoch}:${at[2]}` } },
    "two Last-Event-ID lines": { query: `&since=${epoch}:${at[1]}`, headers: { "last-event-id": [`${epoch}:${at[2]}`, `${epoch}:${at[3]}`] } },
    "two Last-Event-ID lines, the second foreign": { query: `&since=${epoch}:${at[1]}`, headers: { "last-event-id": [`${epoch}:${at[2]}`, "other:1"] } },
    "two since parameters": { query: `&since=${epoch}:${at[1]}&since=${epoch}:${at[2]}` },
    "two since parameters, the first foreign": { query: `&since=other:1&since=${epoch}:${at[2]}` },
    "an empty since": { query: "&since=" },
    "since with no value": { query: "&since" },
    "since in capitals": { query: `&SINCE=${epoch}:${at[1]}` },
    "a plus for a space": { query: `&since=${epoch}:+${at[1]}` },
    "an encoded colon": { query: `&since=${epoch}%3A${at[1]}` },
    "a bare unrelated parameter": { query: `&unknown=1&since=${epoch}:${at[1]}` },
    "frames set to whole": { path: "/api/events?frames=whole", query: `&since=${epoch}:${at[1]}` },
    "frames set to something else": { path: "/api/events?frames=other", query: `&since=${epoch}:${at[1]}` },
    "frames given twice": { path: "/api/events?frames=thread&frames=thread", query: `&since=${epoch}:${at[1]}` },
    "no frames parameter": { path: "/api/events?x=1", query: `&since=${epoch}:${at[1]}` },
    "since only on a stream with no frames parameter": { path: "/api/events", query: `?since=${epoch}:${at[1]}` },
  });
  const outcome = async (server, request) => {
    const result = await connect(server, request);
    if (result.status !== 200) return { status: result.status, body: result.body };
    const base = sequence(cursors.get(server)[3]);
    const [epoch, helloAt] = result.hello.cursor.split(":");
    assert.equal(epoch, server.epoch);
    const placed = (frame) => {
      const { seq, eventId, ...rest } = frame;
      assert.equal(eventId, `${server.epoch}:${seq}`);
      return { ...rest, at: seq - base };
    };
    // The startup config frames a replay from the very beginning includes are compared by startup-catalog-replay.test.mjs.
    const replayed = result.replayed.filter((frame) => !(request.fromTheStart && frame.kind === "config"));
    return { status: 200, hello: { ...result.hello, cursor: Number(helloAt) - base }, replayed: replayed.map(placed) };
  };
  const failures = [];
  for (const { label, query, header, fromTheStart } of cases) {
    const outcomes = [];
    for (const server of pair.servers) {
      const at = cursors.get(server).map(sequence);
      outcomes.push(await outcome(server, { query: query(server.epoch, at), headers: header(server.epoch, at), fromTheStart }));
    }
    const difference = firstDifference(outcomes[0], outcomes[1]);
    if (difference) failures.push(`${label}: node against rust at ${difference}`);
  }
  for (const label of Object.keys(seconds("e", [0, 1, 2, 3]))) {
    const outcomes = [];
    for (const server of pair.servers) {
      const at = cursors.get(server).map(sequence);
      outcomes.push(await outcome(server, seconds(server.epoch, at)[label]));
    }
    const difference = firstDifference(outcomes[0], outcomes[1]);
    if (difference) failures.push(`${label}: node against rust at ${difference}`);
  }
  assert.deepEqual(failures, []);
});

for (const [rule, edit, count, behind] of [
  ["500 frames", (index) => `Edit ${index}`, 260, [1, 100, 497, 499, 500, 501, 502, 520]],
  ["8 million characters", (index) => ({ soul: String(index).padEnd(20_000, "y") }), 150, [1, 100, 150, 180, 185, 190, 195, 200, 250, 290]],
]) {
  test(`a cursor ${rule} behind is resumed or refused exactly as pinned Node does`, { timeout: 180_000 }, async (t) => {
    const pair = await startPair(t);
    const outcomes = new Map();
    for (const server of pair.servers) {
      for (let index = 0; index < count; index++) await server.edit(edit(index));
      const rows = [];
      for (const distance of behind) {
        const latest = Number((await server.cursor()).split(":")[1]);
        const result = await connect(server, { query: `&since=${server.epoch}:${latest - distance}` });
        rows.push({ distance, resumed: result.hello.resumed, replayed: result.replayed.length });
      }
      outcomes.set(server.name, rows);
    }
    assert.deepEqual(outcomes.get("rust"), outcomes.get("node"));
  });
}

test("forty clients may listen at once and each hears the next change, as on pinned Node", { timeout: 120_000 }, async (t) => {
  const pair = await startPair(t);
  const heard = new Map();
  for (const server of pair.servers) {
    const streams = [];
    try {
      for (let index = 0; index < 40; index++) {
        streams.push(await openSse(`${server.url}/api/events?frames=thread`));
        await streams.at(-1).until((frame) => frame.kind === "hello");
      }
      await server.edit("Heard by all");
      heard.set(server.name, await Promise.all(streams.map((stream) => stream.until((frame) => frame.bot?.name === "Heard by all").then(() => true))));
    } catch (error) {
      heard.set(server.name, `${streams.length} connected before: ${error.message}`);
    } finally {
      streams.forEach((stream) => stream.close());
    }
  }
  assert.deepEqual(heard.get("rust"), heard.get("node"));
  assert.equal(heard.get("node").length, 40);
});

const bigSoul = (index) => ({ soul: String(index).padEnd(24_000, "y") });

for (const [size, edits, edit] of [["small", 300, (index) => `Small ${index}`], ["large", 40, bigSoul]]) {
  test(`a client that stops reading for a while and then catches up on ${size} frames misses nothing and keeps its connection`, { timeout: 120_000 }, async (t) => {
    const pair = await startPair(t);
    const caught = new Map();
    for (const server of pair.servers) {
      const before = await server.cursor();
      const client = await stall(server, before);
      t.after(() => client.close());
      for (let index = 0; index < edits; index++) await server.edit(edit(index));
      const latest = Number((await server.cursor()).split(":")[1]);
      const { seen, ended } = await client.catchUp(latest);
      const first = Number(before.split(":")[1]) + 1;
      caught.set(server.name, { ended, frames: seen.length, inOrder: seen.every(({ seq }, at) => seq === first + at) });
    }
    assert.deepEqual(caught.get("rust"), caught.get("node"));
    assert.deepEqual(caught.get("node"), { ended: false, frames: edits * 2, inOrder: true });
  });
}

test("a client that falls far behind is cut loose and starts over when it reconnects, while others keep up", { timeout: 180_000 }, async (t) => {
  const pair = await startPair(t);
  const outcomes = new Map();
  for (const server of pair.servers) {
    const before = await server.cursor();
    const client = await stall(server, before);
    t.after(() => client.close());
    const healthy = await openSse(`${server.url}/api/events?frames=thread&since=${encodeURIComponent(before)}`);
    t.after(() => healthy.close());
    for (let index = 0; index < 400; index++) await server.edit(bigSoul(index));
    const latest = Number((await server.cursor()).split(":")[1]);
    await healthy.until((frame) => frame.seq === latest);
    const heard = healthy.frames.filter((frame) => frame.seq !== undefined).map((frame) => frame.seq);
    const healthyHeardEverything = heard.at(-1) === latest && heard.every((seq, at) => at === 0 || seq === heard[at - 1] + 1);
    const { ended, lastId } = await client.catchUp(latest);
    const again = await connect(server, { headers: { "last-event-id": lastId } });
    outcomes.set(server.name, {
      cutBeforeTheLatest: ended,
      healthyHeardEverything,
      resumed: again.hello.resumed,
    });
  }
  assert.deepEqual(outcomes.get("rust"), outcomes.get("node"));
  assert.deepEqual(outcomes.get("node"), { cutBeforeTheLatest: true, healthyHeardEverything: true, resumed: false });
});

const withoutCursor = ({ cursor: _cursor, ...rest }) => rest;

test("a large snapshot reads, pages and resumes exactly as pinned Node does, also by a client that reads it slowly", { timeout: 120_000 }, async (t) => {
  const pair = await startPair(t, { extra: ["498"] });
  const queries = [
    "/api/bots?messages=200&tail=20", "/api/bots", "/api/bots?messages=1", "/api/bots?messages=0&tail=0", "/api/bots?tail=5",
    "/api/bots?messages=1&messages=2", "/api/bots?messages=bad&messages=2", "/api/bots?unknown=1", "/api/bots?messages=3&unknown=1",
    "/api/bots?open=none&messages=3&tail=1", "/api/bots?messages=%203%20", "/api/bots?messages=0x3", "/api/bots?messages=-1",
  ];
  const results = new Map();
  for (const server of pair.servers) {
    const rows = [];
    for (const path of queries) {
      const response = await fetch(server.url + path);
      const text = await response.text();
      const body = text.startsWith("{") ? JSON.parse(text) : text;
      rows.push({ path, status: response.status, body: response.status === 200 ? withoutCursor(body) : body });
    }
    const url = new URL(server.url);
    const slow = net.connect(Number(url.port), url.hostname);
    slow.pause();
    slow.write(`GET ${snapshotPath} HTTP/1.1\r\nHost: ${url.host}\r\nConnection: close\r\n\r\n`);
    const chunks = [];
    await new Promise((resolve) => setImmediate(resolve));
    slow.on("data", (chunk) => chunks.push(chunk));
    slow.resume();
    await once(slow, "close");
    const raw = Buffer.concat(chunks).toString("utf8");
    const wire = JSON.parse(raw.slice(raw.indexOf("\r\n\r\n") + 4).replace(/^[0-9a-f]+\r\n/i, "").replace(/\r\n0\r\n\r\n$/, ""));
    rows.push({ path: "read in two steps", body: withoutCursor(wire) });
    results.set(server.name, { rows, size: JSON.stringify(rows[0].body).length });
  }
  assert.ok(results.get("node").size > 128 * 1024, `${results.get("node").size} bytes`);
  const different = [];
  for (const [at, row] of results.get("node").rows.entries()) {
    const difference = firstDifference(row, results.get("rust").rows[at]);
    if (difference) different.push(`${row.path}: node against rust at ${difference}`);
  }
  assert.deepEqual(different, []);
  for (const server of pair.servers) {
    const cursor = await server.cursor();
    const result = await connect(server, { query: `&since=${encodeURIComponent(cursor)}` });
    assert.equal(result.hello.resumed, true);
  }
});

const startupFrames = async (server) => {
  const { replayed } = await connect(server, { query: `&since=${server.epoch}:0` });
  return replayed.filter((frame) => frame.kind === "config").map((frame) => frame.seq);
};
const modelFiles = (server) => readdirSync(join(server.dataDir, "providers/engine-models")).sort();

test("every engine's startup list refresh sends one config frame, the Claude one too while the dispatch switch is on", { timeout: 60_000 }, async (t) => {
  const pair = await startPair(t, { rustEnv: { OMB_CLAUDE_DISPATCH: "1" } });
  const sequence = async (server) => Number((await server.cursor()).split(":")[1]);
  await waitFor(async () => (await sequence(pair.rust)) === (await sequence(pair.node)), 20_000);
  assert.deepEqual(modelFiles(pair.rust), modelFiles(pair.node));
  assert.ok(modelFiles(pair.node).includes("claude.json"));
  assert.deepEqual(await startupFrames(pair.rust), await startupFrames(pair.node));
  assert.equal((await startupFrames(pair.node)).length, 9);
});

test("with the dispatch switch off Rust leaves a Claude with a CLI and no saved list unread, and says so in one frame fewer", { timeout: 60_000 }, async (t) => {
  const pair = await startPair(t);
  await waitFor(() => modelFiles(pair.rust).includes("grokBuild.json"), 20_000);
  assert.deepEqual(modelFiles(pair.node).filter((file) => !modelFiles(pair.rust).includes(file)), ["claude.json"]);
  assert.deepEqual([(await startupFrames(pair.node)).length, (await startupFrames(pair.rust)).length], [9, 8]);
});
