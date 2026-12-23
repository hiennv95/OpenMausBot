import assert from "node:assert/strict";
import { chmod } from "node:fs/promises";
import { test } from "node:test";
import { ACME, CLOUD, LAPTOP, fixture, timeless } from "./bot-move-rest-harness.mjs";

const SEEDED_AT = 1_700_000_000_000;
const REMOTE = "https://example.com/mcp";
const callback = (port) => `http://localhost:${port}/mcp-oauth/callback`;

/** Entries of config.json `mcpServers`, valid and not, that the two servers must classify alike. */
const servers = (own) => ({
  "cmd-good": { command: "npx", args: ["-y", "x"], env: { A: "1" } },
  "cmd-typed": { type: "stdio", command: "node" },
  "cmd-trim": { command: "  node  " },
  "cmd-blank": { command: "   " },
  "cmd-off": { command: "node", enabled: false },
  "cmd-on": { command: "node", enabled: true },
  "cmd-enabled-text": { command: "node", enabled: "yes" },
  "cmd-extra": { command: "node", extra: 1 },
  "cmd-env-digit": { command: "node", env: { "1A": "x" } },
  "cmd-env-omb": { command: "node", env: { OMB_X: "1" } },
  "cmd-env-ogb": { command: "node", env: { OGB_X: "1" } },
  "cmd-env-node-one": { command: "node", env: { ELECTRON_RUN_AS_NODE: "1" } },
  "cmd-env-node-zero": { command: "node", env: { ELECTRON_RUN_AS_NODE: "0" } },
  "cmd-env-number": { command: "node", env: { A: 1 } },
  "cmd-env-64": { command: "node", env: Object.fromEntries(Array.from({ length: 64 }, (_, i) => [`K${i}`, "v"])) },
  "cmd-env-65": { command: "node", env: Object.fromEntries(Array.from({ length: 65 }, (_, i) => [`K${i}`, "v"])) },
  "cmd-args-64": { command: "node", args: Array.from({ length: 64 }, () => "a") },
  "cmd-args-65": { command: "node", args: Array.from({ length: 65 }, () => "a") },
  "cmd-args-number": { command: "node", args: [1] },
  "cmd-args-null": { command: "node", args: null },
  "cmd-arg-long": { command: "node", args: ["a".repeat(4_097)] },
  "cmd-1024": { command: "c".repeat(1_024) },
  "cmd-1025": { command: "c".repeat(1_025) },
  "cmd-emoji-1024": { command: "\u{1F600}".repeat(1_024) },
  "cmd-emoji-1025": { command: "\u{1F600}".repeat(1_025) },
  "cmd-runs-on": { command: "node", runsOn: { environmentId: "other-1", label: "Desk" } },
  "cmd-runs-on-space": { command: "node", runsOn: { environmentId: "a b", label: "Desk" } },
  "cmd-runs-on-blank": { command: "node", runsOn: { environmentId: "a", label: "  " } },
  "cmd-runs-on-extra": { command: "node", runsOn: { environmentId: "a", label: "x", more: 1 } },
  "cmd-runs-on-null": { command: "node", runsOn: null },
  "cmd-own-bot": { command: "node", bot: own },
  "cmd-other-bot": { command: "node", bot: "somebody-else" },
  "cmd-bot-space": { command: "node", bot: "has space" },
  "cmd-budget-zero": { command: "node", resultBudget: 0 },
  "cmd-budget-max": { command: "node", resultBudget: 2_000_000 },
  "cmd-budget-over": { command: "node", resultBudget: 2_000_001 },
  "cmd-budget-negative": { command: "node", resultBudget: -1 },
  "cmd-budget-fraction": { command: "node", resultBudget: 1.5 },
  "cmd-budget-text": { command: "node", resultBudget: "5" },
  "cmd-apps-off": { command: "node", apps: false },
  "cmd-apps-text": { command: "node", apps: "no" },
  "web-good": { url: REMOTE },
  "web-http": { type: "http", url: REMOTE },
  "web-sse": { type: "sse", url: "http://example.com/sse" },
  "web-type-ws": { type: "ws", url: REMOTE },
  "web-type-only": { type: "http" },
  "web-ftp": { url: "ftp://example.com/x" },
  "web-credentials": { url: "https://user:pass@example.com/x" },
  "web-user-only": { url: "https://user@example.com/x" },
  "web-not-a-url": { url: "example.com" },
  "web-padded": { url: `  ${REMOTE}  ` },
  "web-long": { url: `https://example.com/${"p".repeat(2_040)}` },
  "web-command": { url: REMOTE, command: "node" },
  "web-headers": { url: REMOTE, headers: { Authorization: "Bearer x", "X-Other": "a\n" } },
  "web-header-name": { url: REMOTE, headers: { "bad name": "x" } },
  "web-header-newline": { url: REMOTE, headers: { X: "a\nb" } },
  "web-headers-32": { url: REMOTE, headers: Object.fromEntries(Array.from({ length: 32 }, (_, i) => [`X${i}`, "v"])) },
  "web-headers-33": { url: REMOTE, headers: Object.fromEntries(Array.from({ length: 33 }, (_, i) => [`X${i}`, "v"])) },
  "web-oauth-empty": { url: REMOTE, oauth: {} },
  "web-oauth-id": { url: REMOTE, oauth: { clientId: "client" } },
  "web-oauth-scopes": { url: REMOTE, oauth: { scopes: ["read", "read"] } },
  "web-oauth-secret-no-id": { url: REMOTE, oauth: { clientSecret: "s", scopes: ["a"] } },
  "web-oauth-redirect-no-id": { url: REMOTE, oauth: { scopes: ["a"], redirectUri: callback(5000) } },
  "web-oauth-https": { url: REMOTE, oauth: { clientId: "c", redirectUri: "https://example.com/mcp-oauth/callback" } },
  "web-oauth-loopback": { url: REMOTE, oauth: { clientId: "c", redirectUri: callback(5000) } },
  "web-oauth-default-port": { url: REMOTE, oauth: { clientId: "c", redirectUri: callback(80) } },
  "web-oauth-low-port": { url: REMOTE, oauth: { clientId: "c", redirectUri: callback(1000) } },
  "web-oauth-high-port": { url: REMOTE, oauth: { clientId: "c", redirectUri: callback(65_535) } },
  "web-oauth-over-port": { url: REMOTE, oauth: { clientId: "c", redirectUri: callback(65_536) } },
  "web-oauth-path": { url: REMOTE, oauth: { clientId: "c", redirectUri: "https://example.com/other" } },
  "web-oauth-query": { url: REMOTE, oauth: { clientId: "c", redirectUri: "https://example.com/mcp-oauth/callback?x=1" } },
  "web-oauth-bad-scope": { url: REMOTE, oauth: { clientId: "c", scopes: ["has space"] } },
  "web-oauth-extra": { url: REMOTE, oauth: { clientId: "c", more: 1 } },
  "web-runs-on": { url: REMOTE, runsOn: { environmentId: "other-1", label: "Desk" } },
  "web-off": { url: REMOTE, enabled: false },
  "text-entry": "npx x",
  "null-entry": null,
  "list-entry": [],
  "agents": { command: "node" },
  "Upper-Name": { command: "node" },
  "1-digit": { command: "node" },
  [`n${"a".repeat(31)}`]: { command: "node" },
  [`n${"a".repeat(32)}`]: { command: "node" },
  "ok_name-1": { command: "node" },
});

const NAMES = ["m1", "m2", "m3", "m4", "m5", "b1", "b2", "b3", "r1", "r2", "r3", "r4", "f1", "frame"];
const line = (name, extra = "", had = "") => `store.patchBot(bots.${name}, { movedTo: { team: ${JSON.stringify(CLOUD)}, state: "moved", at: ${SEEDED_AT}${had} }, hidden: true${extra} });`;
const ARRANGE = [
  line("m1", "", ", had: { mcp: [] }"),
  line("m2", ', mcpServers: ["cmd-good", "cmd-typed", "web-good", "ghost", "cmd-off", "cmd-bad"]', ', had: { mcp: ["cmd-good"] }'),
  line("m3", ", mcpServers: []", ", had: { mcp: [] }"),
  line("m4", "", ", had: { mcp: null }"),
  line("m5", ', mcpServers: ["cmd-good"]'),
  line("b1", "", ", had: { mcp: [] }"),
  line("b2"),
  line("b3", ', mcpServers: ["cmd-good", "cmd-typed"]', ', had: { mcp: ["cmd-good"] }'),
  line("f1", "", ", had: { mcp: [] }"),
  line("frame", "", ", had: { mcp: [] }"),
].join("\n");

const held = (at, team = CLOUD) => `{ movedTo: { team: ${JSON.stringify(team)}, state: "moving", at: ${at}, back: true, had: { mcp: [] } }, hidden: true`;
const RESUME = (name, at, team) => `store.patchBot(bots.${name}, ${held(at, team)}, mcpServers: ["cmd-good", "web-good", "cmd-typed"] });`;
const resumeArrange = [["r1", 11, CLOUD], ["r2", 12, CLOUD], ["r3", 13, CLOUD], ["r4", 14, CLOUD]].map(([name, at, team]) => RESUME(name, at, team)).join("\n");

const facts = (from, hold, off) => ({ v: 1, from, hold, at: 5, place: "computer", on: { routines: [], webhooks: [], appEvents: [] }, offHere: { webhooks: [], appEvents: [], mcpServers: off } });

for (const format of [2, 3]) {
  test(`MCP servers that arrive with a bot match pinned Node on format ${format}`, { skip: process.platform === "win32", timeout: 600_000 }, async (t) => {
    const world = await fixture(t, format, {
      names: NAMES,
      arrange: `${ARRANGE}\n${resumeArrange}`,
      config: (ids) => ({ mcpServers: servers(ids.m1) }),
      files: (ids) => ({
        "bot-arrivals.json": {
          [ids.r1]: facts(CLOUD, 11, ["cmd-good"]),
          [ids.r2]: facts(LAPTOP, 12, ["cmd-good"]),
          [ids.r3]: facts(CLOUD, 99, ["cmd-good"]),
          [ids.r4]: facts(CLOUD, 14, ["cmd-good"]),
        },
      }),
    });
    const { ids, move, state, record, agree, reboot, cross } = world;
    const returning = (bot, team = CLOUD) => move(bot, { v: 1, state: "returning", team });
    const arrived = (bot, team = CLOUD, on = []) => move(bot, { v: 1, state: "arrived", team, on });
    const off = (answer) => answer.node.body.arrived.offHere.mcpServers;

    await t.test("the servers a bot did not use here before are switched off as it arrives", async () => {
      for (const bot of ["m1", "m2", "m3", "m4", "m5"]) await returning(bot);
      await agree("returning");
      assert.deepEqual((await record("m1")).movedTo.had, { mcp: [] });
      assert.deepEqual((await record("m5")).movedTo.had, { mcp: ["cmd-good"] });
      await reboot();
      const first = await arrived("m1");
      assert.equal(first.node.status, 200, JSON.stringify(first.node));
      const commands = off(first);
      for (const name of ["cmd-good", "cmd-typed", "cmd-trim", "cmd-on", "cmd-env-node-one", "cmd-1024", "cmd-emoji-1024", "cmd-own-bot", "ok_name-1"]) {
        assert.ok(commands.includes(name), `${name} is a command server here`);
      }
      for (const name of ["cmd-blank", "cmd-off", "cmd-env-omb", "cmd-1025", "cmd-emoji-1025", "cmd-runs-on", "cmd-other-bot", "web-good", "agents", "Upper-Name"]) {
        assert.ok(!commands.includes(name), `${name} is not`);
      }
      await agree("m1 arrived");
      assert.ok((await record("m1")).mcpServers.includes("web-good"), "the bot keeps every server that is not a command");
      assert.ok(!(await record("m1")).mcpServers.includes("cmd-good"));
      const second = off(await arrived("m2"));
      assert.ok(!second.includes("cmd-good") && second.includes("cmd-typed"), "only what the bot did not use before");
      await arrived("m3");
      await arrived("m4");
      await arrived("m5");
      await agree("the rest arrived");
      assert.deepEqual((await record("m2")).mcpServers.filter((name) => name === "web-good" || name === "ghost"), ["web-good", "ghost"]);
      assert.deepEqual((await record("m3")).mcpServers, []);
      for (const bot of ["m1", "m2", "m3", "m4", "m5"]) await state(bot);
    });

    await t.test("the same arrival asked again answers the same and changes nothing", async () => {
      const before = await agree("before");
      for (const bot of ["m1", "m2", "m3"]) await arrived(bot);
      await arrived("m1", ACME);
      await returning("m1", ACME);
      assert.deepEqual(await agree("asked again"), before);
    });

    await t.test("a bot that comes back to a place that ended switches off what it did not use here", async () => {
      for (const bot of ["b1", "b2", "b3"]) {
        await move(bot, { v: 1, state: "back", team: LAPTOP });
        await move(bot, { v: 1, state: "back", team: ACME });
      }
      await agree("a line that names another place");
      for (const bot of ["b1", "b2", "b3"]) await move(bot, { v: 1, state: "back", team: CLOUD });
      await agree("back");
      assert.ok(!(await record("b1")).mcpServers.includes("cmd-good"));
      assert.deepEqual((await record("b3")).mcpServers, ["cmd-good"]);
      for (const bot of ["b1", "b2", "b3"]) {
        await move(bot, { v: 1, state: "back", team: CLOUD });
        await state(bot);
      }
    });

    await t.test("an arrival that stopped half-way goes on from what it kept", async () => {
      for (const bot of ["r1", "r2", "r3", "r4"]) await state(bot);
      const kept = await arrived("r1");
      assert.deepEqual(off(kept), ["cmd-good"], "the kept facts, not facts made again");
      assert.deepEqual((await record("r1")).mcpServers, ["web-good", "cmd-typed"]);
      const again = await arrived("r2");
      assert.ok(off(again).includes("cmd-typed"), "facts that name another place are made again");
      assert.ok((await arrived("r3")).node.body.arrived.hold !== 99, "facts of another hold are made again");
      assert.deepEqual(off(await arrived("r4")), ["cmd-good"], "a bot that already arrived answers what was kept");
      await agree("resumed");
      await arrived("r1");
    });

    await t.test("a write that fails leaves the bot held and nothing switched, and the same ask then goes through", async () => {
      await returning("f1");
      const before = await agree("held");
      for (const side of [world.live.node, world.live.rust]) await chmod(side.dir, 0o555);
      let answers;
      try {
        answers = await Promise.all([world.live.node, world.live.rust].map((side) => world.request(side.url, `/api/bot-moves/${ids.f1}`, {
          method: "POST", headers: { "content-type": "application/json", ...world.ownerHeaders(side.url) },
          body: JSON.stringify({ v: 1, state: "arrived", team: CLOUD, on: [] }),
        })));
      } finally {
        for (const side of [world.live.node, world.live.rust]) await chmod(side.dir, 0o755);
      }
      for (const answer of answers) assert.ok(answer.status >= 500, JSON.stringify(answer));
      assert.deepEqual(await agree("a failed write"), before);
      assert.ok((await record("f1")).movedTo.back, "still held");
      const done = await arrived("f1");
      assert.equal(done.node.status, 200);
      await agree("the ask repeated");
    });

    await t.test("a bot that arrives changes for phones and the app with the same frames", async () => {
      await returning("frame");
      for (const stream of world.live.streams) stream.frames.length = 0;
      await arrived("frame");
      const marker = ids.frame;
      const settled = (stream) => stream.until((frame) => frame.kind === "bot" && frame.bot.id === marker && frame.bot.movedTo === undefined && frame.bot.hidden === false, 10_000);
      await Promise.all(world.live.streams.map(settled));
      const shape = (frame) => timeless({ kind: frame.kind, id: frame.bot?.id, movedTo: frame.bot?.movedTo, hidden: frame.bot?.hidden, mcpServers: frame.bot?.mcpServers });
      const frames = world.live.streams.map((stream) => stream.frames.filter((frame) => !["hello", "ping"].includes(frame.kind)).map(shape));
      assert.deepEqual(frames[1], frames[0]);
      await agree("frames");
    });

    await t.test("each opens the folder the other wrote", async () => {
      await cross();
      for (const bot of NAMES) await state(bot);
      await arrived("m1");
      await agree("after the swap");
    });
  });
}
