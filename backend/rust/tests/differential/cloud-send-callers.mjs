import { randomUUID } from "node:crypto";
import assert from "node:assert/strict";
import { realpathSync } from "node:fs";
import { fixture, ownerHeader, request } from "./bot-move-rest-harness.mjs";

export const phone = (token) => ({ authorization: `Bearer ${token}` });
const json = { "content-type": "application/json" };

export async function pair(side, owner, scopes) {
  const post = (path, body, headers) => request(side.url, path, { method: "POST", headers: { ...json, ...headers }, body: JSON.stringify(body) });
  const invite = await post("/api/auth/pairing", { scopes }, { origin: side.url, [ownerHeader]: owner });
  const paired = await post("/api/auth/pair", { code: invite.body.code, label: "p", cookie: false, attemptId: randomUUID() });
  return { token: paired.body.token, id: paired.body.session.id };
}

export const SERVERS = {
  "one owner": () => ({}),
  "two admins": () => ({ signIn: { admins: ["a@example.test", "b@example.test"] } }),
  "a member": () => ({ signIn: { members: ["m@example.test"] } }),
};

/** A pair of servers and, on each, every kind of caller the routes tell apart. */
/** `bot-link sign-in` exists only where pinned Node lets the caller start a link, which a second admin cannot. */
export async function callers(t, format, options) {
  const live = await fixture(t, format, options);
  const sides = [live.live.node, live.live.rust];
  const admin = [];
  const chat = [];
  const revoked = [];
  const link = [];
  for (const side of sides) {
    admin.push(await pair(side, live.owner, ["admin", "client"]));
    chat.push(await pair(side, live.owner, ["client"]));
    revoked.push(await pair(side, live.owner, ["admin", "client"]));
  }
  for (let i = 0; i < 2; i++) await request(sides[i].url, `/api/auth/sessions/${revoked[i].id}`, { method: "DELETE", headers: live.ownerHeaders(sides[i].url) });
  for (let i = 0; i < 2; i++) {
    const made = await request(sides[i].url, "/api/bot-link/pair", { method: "POST", headers: { ...json, ...phone(admin[i].token) }, body: JSON.stringify({ computer: { id: "computer-a", name: "A" }, name: "Desk", kind: "computer" }) });
    link.push(made.body?.token ? { token: made.body.token } : null);
  }
  const who = {
    owner: (url) => live.ownerHeaders(url),
    "owner without origin": () => ({ [ownerHeader]: live.owner }),
    "admin phone": (url, i) => phone(admin[i].token),
    "chat phone": (url, i) => phone(chat[i].token),
    "revoked phone": (url, i) => phone(revoked[i].token),
    companion: (url) => ({ ...live.ownerHeaders(url), "x-openmausbot-companion": "1" }),
    "companion without token": () => ({ "x-openmausbot-companion": "1" }),
    "browser page": (url) => ({ origin: url, "sec-fetch-site": "same-origin" }),
    "browser page with owner token": (url) => ({ ...live.ownerHeaders(url), "sec-fetch-site": "same-origin" }),
    ...(link.every(Boolean) ? { "bot-link sign-in": (url, i) => phone(link[i].token) } : {}),
    "no sign-in": () => ({}),
  };
  const ask = (side, i, caller, method, path, body) => {
    const headers = who[caller](side.url, i);
    return request(side.url, path, { method, headers: body === undefined ? headers : { ...json, ...headers }, body });
  };
  const both = (caller, method, path, body) => Promise.all(sides.map((side, i) => ask(side, i, caller, method, path, body)));
  return { live, sides, who: Object.keys(who), headers: (caller, i) => who[caller](sides[i].url, i), both, ask, admin };
}

/** An answer with the parts that must agree: status, the headers a client acts on, and the body as text. */
export async function whole(side, headers, method, path, body) {
  const response = await fetch(side.url + path, { method, headers: body === undefined ? headers : { ...json, ...headers }, ...(body === undefined ? {} : { body }), signal: AbortSignal.timeout(20_000) });
  const bytes = Buffer.from(await response.arrayBuffer());
  const kept = Object.fromEntries(["content-type", "content-length", "cache-control", "x-content-type-options"].map((name) => [name, response.headers.get(name)]));
  return { status: response.status, headers: kept, bytes };
}

/** A value with each side's data folder, however spelled, written as <dir>. */
export const dirless = (side, value) => {
  const text = JSON.stringify(value);
  return JSON.parse([realpathSync(side.dir), side.dir].reduce((left, dir) => left.split(dir).join("<dir>"), text));
};

export const OWNER = "owner";
export const fetchBoth = (found, caller, method, path, body) => Promise.all(found.sides.map((side, i) => whole(side, found.headers(caller, i), method, path, body)));

/** An answer as the parts that must agree: status, the headers a client acts on, and the body. */
export function view(side, answer) {
  const json = answer.headers["content-type"]?.includes("json");
  const headers = json ? { ...answer.headers, "content-length": null } : answer.headers;
  return { status: answer.status, headers, body: dirless(side, json && answer.bytes.length ? JSON.parse(answer.bytes.toString()) : answer.bytes.toString("base64")) };
}

export async function same(found, caller, method, path, body) {
  const [theirs, ours] = await fetchBoth(found, caller, method, path, body);
  assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), `${caller} ${method} ${path}`);
  return { status: theirs.status, body: view(found.sides[0], theirs).body, bytes: theirs.bytes };
}

