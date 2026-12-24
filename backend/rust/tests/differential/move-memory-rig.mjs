import assert from "node:assert/strict";
import { lstatSync, mkdirSync, readdirSync, readFileSync, readlinkSync, symlinkSync, utimesSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fetchBoth, view } from "./cloud-send-callers.mjs";
import { firstDiff } from "./move-manifest-rig.mjs";

export const MEMORY = "/api/cloud-send/memory";
export const MANIFEST = "/api/cloud-send/manifest";
export const owner = "admin phone";
export const fact = (extra = {}) => ({ id: "fact-1", text: "likes tea", line: "- 2026-12-01 · learned by One · likes tea", botId: "bot-1", botName: "One", at: 5, ...extra });

const FILES = /^(MEMORY\.md|memory|team-memory|profile-learned|section-contexts|config\.json)/u;

/** What a data folder holds that a memory merge may touch, by relative path: text of files, `->` target of links, `/` for folders. */
export function listing(dir) {
  const out = {};
  const walk = (path, prefix) => {
    for (const entry of readdirSync(path, { withFileTypes: true })) {
      const name = `${prefix}${entry.name}`;
      if (["messages.db", "registry.db", "tmp", "attachments", "task-workspaces"].some((skipped) => name.startsWith(skipped))) continue;
      const full = join(path, entry.name);
      if (entry.isSymbolicLink()) out[name] = `-> ${readlinkSync(full).split("/").at(-1)}`;
      else if (entry.isDirectory()) {
        if (name.startsWith("workspaces/") || name === "workspaces" || name === "memory-journal") walk(full, `${name}/`);
      } else if (FILES.test(entry.name) || /(^|\/)memory(\/|-journal)/u.test(name)) out[name] = readFileSync(full, "utf8");
    }
  };
  walk(dir, "");
  return out;
}

/** A listing with what each server makes up for itself written alike: a journal row made at the merge (its id and time), the settings
 * (each fixture writes its own, so only the profile is compared), a dated copy of them (counted, not read) and the random key of a team section. */
export function settled(found) {
  const out = {};
  let copies = 0;
  for (const [name, text] of Object.entries(found).sort(([a], [b]) => (a < b ? -1 : 1))) {
    if (name === "section-contexts.json") continue;
    if (name === "config.json") {
      try { out[name] = JSON.stringify(JSON.parse(text).profile ?? null); } catch { out[name] = text; }
    } else if (name.startsWith("config.json.bak.")) out[`config.json.bak.#${copies++}`] = "#";
    else if (name.includes("memory-journal/")) {
      out[name] = text.split("\n").map((row) => {
        try { const entry = JSON.parse(row); return entry.via === "move" && entry.actor === "import" ? JSON.stringify({ ...entry, id: "#", at: 0 }) : row; } catch { return row; }
      }).join("\n");
    } else out[name] = text;
  }
  return out;
}

/** The same file in both data folders, with the same modification time. */
export function put(found, path, text, mtimeSeconds) {
  for (const side of found.sides) {
    const full = join(side.dir, path);
    mkdirSync(dirname(full), { recursive: true });
    writeFileSync(full, text);
    if (mtimeSeconds !== undefined) utimesSync(full, mtimeSeconds, mtimeSeconds);
  }
}

export function link(found, path, target) {
  for (const side of found.sides) {
    const full = join(side.dir, path);
    mkdirSync(dirname(full), { recursive: true });
    symlinkSync(target, full);
  }
}

export const modified = (dir, path) => lstatSync(join(dir, path)).mtimeMs;

const OWN = /^[a-z]\d$/u;
/** The journal rows this merge made for itself carry a random id and the time it was made: both are written #, in a memory read and in a manifest's list of ids. */
export function unrandom(body) {
  if (!body || typeof body !== "object") return body;
  if (Array.isArray(body.journal)) {
    body.journal = body.journal.map((entry) => (entry && typeof entry === "object" && "ids" in entry
      ? { ...entry, ids: entry.ids.map((id) => (OWN.test(id) ? id : "#")) }
      : entry && typeof entry === "object" && entry.via === "move" && entry.actor === "import" ? { ...entry, id: "#", at: 0 } : entry));
  }
  return body;
}

/** An asker that sends one request to both servers and requires the same answer; masks only `space` (the disk's free bytes) and what `unrandom` says. */
export function asker(found, { files = false } = {}) {
  return async (caller, method, path, body, label = "") => {
    const raw = body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body);
    const [theirs, ours] = await fetchBoth(found, caller, method, path, raw);
    const [want, got] = [view(found.sides[0], theirs), view(found.sides[1], ours)];
    if (want.body?.space) want.body.space = "disk";
    if (got.body?.space) got.body.space = "disk";
    unrandom(want.body);
    unrandom(got.body);
    assert.deepEqual(got, want, `${caller} ${method} ${path} ${raw?.slice(0, 100) ?? ""} ${label} ${firstDiff(got, want)}`);
    if (files) assert.deepEqual(settled(listing(found.sides[1].dir)), settled(listing(found.sides[0].dir)), `files after ${method} ${path} ${raw?.slice(0, 100) ?? ""} ${label}`);
    return want;
  };
}
