// Calls every `/api/internal/*` route the pinned Node server names, as each kind of caller, on both servers. Where Node's
// gate refuses a caller (401 or 403), Rust must give the same answer; where Node lets the caller through, Rust must not
// refuse it at the gate, and it either answers as Node does or says 501 for a route it has not ported.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { upstreamPath } from "../../../../verification/upstream-source.mjs";
import { both, bot } from "./agents-rig.mjs";

/** What `server/index.ts` answers before any route runs; a route's own refusal (a bot's role, a switch that is off) is not here. */
const GATE_WORDS = [
  "unauthorized", "this internal capability cannot access that service", "the internal capability belongs to a different bot",
  "the internal capability belongs to a different conversation", "this conversation was opened through the Bot API",
];
const gate = (answer) => [401, 403].includes(answer.status) && GATE_WORDS.some((words) => String(answer.body?.error).startsWith(words));
const refusal = (answer) => [401, 403].includes(answer.status);
const ROUTES = [
  ...new Set([...readFileSync(upstreamPath("server/index.ts"), "utf8").matchAll(/"(\/api\/internal\/[A-Za-z0-9_-]+(?:\/[A-Za-z0-9_-]+)*)"/g)].map((match) => match[1])),
].filter((path) => !/^\/api\/internal\/(?:x\/unknown|research\/unknown|other|computer\/other|threads\/t-ahead\/close)$/.test(path)).sort();

const callers = (rigged) => ({
  agent: rigged.token, none: null, forged: `Bearer ${"ab".repeat(32)}`, hooks: rigged.hooks,
});

async function sweep(rigged, label, token) {
  const out = {};
  for (const path of ROUTES) {
    for (const method of ["GET", "POST"]) {
      out[`${method} ${path}`] = await rigged.agent(path, token, method, method === "POST" ? {} : undefined);
    }
  }
  const strangers = {};
  for (const path of ["/api/internal/agents", "/api/internal/rooms", "/api/internal/threads", "/api/internal/session-search?q=x"]) {
    const joiner = path.includes("?") ? "&" : "?";
    strangers[`self ${path}`] = await rigged.agent(`${path}${joiner}self=${rigged.ids.peer.bot}`, token);
    strangers[`from ${path}`] = await rigged.agent(`${path}${joiner}fromBotId=${rigged.ids.peer.bot}`, token);
    strangers[`thread ${path}`] = await rigged.agent(`${path}${joiner}fromThreadId=${rigged.ids.peer.thread}`, token);
  }
  for (const path of ["/api/internal/post-to-thread", "/api/internal/coordinate-bots", "/api/internal/create-bot"]) {
    strangers[`body bot ${path}`] = await rigged.agent(path, token, "POST", { fromBotId: rigged.ids.peer.bot });
    strangers[`body thread ${path}`] = await rigged.agent(path, token, "POST", { fromThreadId: rigged.ids.peer.thread });
  }
  return { label, routes: out, strangers };
}

test("each internal route gives each kind of caller the answer pinned Node gives at its gate", { skip: process.platform === "win32", timeout: 600_000 }, async (t) => {
  const spec = { bots: [bot("asker", { section: "Ops" }), bot("peer", { section: "Ops" })] };
  const { node, rust } = await both(t, spec, async (rigged) => {
    const kinds = callers(rigged);
    const result = {};
    for (const [name, token] of Object.entries(kinds)) result[name] = await sweep(rigged, name, token);
    await rigged.end();
    result.ended = await sweep(rigged, "ended", kinds.agent);
    result.endedHooks = await sweep(rigged, "endedHooks", kinds.hooks);
    return result;
  });
  const rows = [];
  const problems = [];
  for (const kind of Object.keys(node)) {
    for (const part of ["routes", "strangers"]) {
      for (const [key, answer] of Object.entries(node[kind][part])) {
        const other = rust[kind][part][key];
        const gated = gate(answer);
        const same = JSON.stringify(other) === JSON.stringify(answer);
        const verdict = same ? "same" : gated ? "DIFFERENT" : other.status === 501 ? (refusal(answer) ? "not ported (the route refuses this caller itself)" : "not ported") : refusal(other) ? "OVER-REFUSED" : "answers differ";
        rows.push(`${kind}\t${key}\tnode ${answer.status}\trust ${other.status}\t${verdict}`);
        if (gated && !same) problems.push(`${kind} ${key}: Node ${JSON.stringify(answer)} Rust ${JSON.stringify(other)}`);
        if (!gated && refusal(other) && !same) problems.push(`${kind} ${key}: Node ${answer.status} Rust refused ${JSON.stringify(other)}`);
      }
    }
  }
  if (process.env.OMB_AUTHORITY_TABLE) console.log(rows.join("\n"));
  assert.deepEqual(problems, []);
});
