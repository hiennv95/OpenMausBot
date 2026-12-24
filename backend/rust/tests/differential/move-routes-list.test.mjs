import assert from "node:assert/strict";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { SERVERS, callers, fetchBoth, view } from "./cloud-send-callers.mjs";

const KNOWN = fileURLToPath(new URL("../../../../verification/baselines/2026-12-24-move-manifest/differing-routes.txt", import.meta.url));
const METHODS = ["GET", "POST", "PUT", "PATCH", "DELETE"];
const PATHS = [
  "/api/cloud-send", "/api/cloud-send?item=bot:x", "/api/cloud-send?move=1", "/api/cloud-send?bot=x", "/api/cloud-send?scope=gone",
  "/api/cloud-send/scope", "/api/cloud-send/home", "/api/cloud-send/lease", "/api/cloud-send/arrived", "/api/cloud-send/automations-off",
  "/api/cloud-send/kind", "/api/cloud-send/kind?key=routine:x", "/api/cloud-send/manifest", "/api/cloud-send/manifest?files=0",
  "/api/cloud-send/changes", "/api/cloud-send/changes?bots=x", "/api/cloud-send/memory", "/api/cloud-send/memory?bot=x",
  "/api/cloud-send/verify-secrets", "/api/cloud-send/copied", "/api/cloud-send/files", "/api/cloud-send/chats", "/api/cloud-send/chats/ids",
  "/api/cloud-send/chats/rows", "/api/cloud-send/chats/verify", "/api/cloud-send/chats/attachments", "/api/cloud-send/chats/settings",
  "/api/cloud-send/chats/owner", "/api/cloud-send/chats/attachment/x", "/api/cloud-send/nothing", "/api/move/freeze",
];
const BODIES = ["{}", '{"v":1}'];
const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g;

/** Masked: a token made at random (a UUID), and the disk's free bytes, which move between two reads. */
function masked(side, answer) {
  const seen = view(side, answer);
  if (seen.body?.space) seen.body.space = "disk";
  return JSON.parse(JSON.stringify(seen).replace(UUID, "<uuid>"));
}

async function sweep(t, format, server, config) {
  const found = await callers(t, format, { names: ["one"], config });
  const differing = new Map();
  for (const caller of found.who) {
    for (const method of METHODS) {
      for (const path of PATHS) {
        for (const body of method === "GET" ? [undefined] : BODIES) {
          const [theirs, ours] = await fetchBoth(found, caller, method, path, body);
          const [want, got] = [masked(found.sides[0], theirs), masked(found.sides[1], ours)];
          try { assert.deepEqual(got, want); } catch {
            const key = `${server} | ${method} ${path}${body === undefined ? "" : ` ${body}`}`;
            const row = differing.get(key) ?? new Map();
            row.set(caller, `${want.status}/${got.status}`);
            differing.set(key, row);
          }
        }
      }
    }
  }
  return { differing, total: found.who.length * PATHS.length * (METHODS.length - 1) * BODIES.length + found.who.length * PATHS.length };
}

const merged = new Map();
for (const [server, config] of Object.entries(SERVERS)) {
  for (const format of [2, 3]) {
    test(`every method and path of a move, Node and Rust, format ${format}, ${server}`, { timeout: 1_800_000 }, async (t) => {
      const { differing, total } = await sweep(t, format, server, config);
      assert.ok(total > 1000, `${total} answers compared`);
      for (const [key, callersOf] of differing) {
        const row = merged.get(key) ?? new Map();
        for (const [caller, statuses] of callersOf) row.set(caller, statuses);
        merged.set(key, row);
      }
    });
  }
}

test("the routes that answer differently are the recorded list", { timeout: 60_000 }, () => {
  const lines = [...merged].map(([key, row]) => `${key} :: ${[...row].map(([caller, statuses]) => `${caller} ${statuses}`).sort().join("; ")}`).sort();
  if (process.env.OMB_ROUTES_LIST_OUT) writeFileSync(process.env.OMB_ROUTES_LIST_OUT, lines.join("\n") + "\n");
  const known = existsSync(KNOWN) ? readFileSync(KNOWN, "utf8").split("\n").filter(Boolean) : [];
  assert.deepEqual(lines, known);
});
