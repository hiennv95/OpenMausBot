import assert from "node:assert/strict";
import { createHash, randomBytes } from "node:crypto";
import { test } from "node:test";
import { ownerHeader, request } from "./bot-move-rest-harness.mjs";
import { SERVERS, callers } from "./cloud-send-callers.mjs";

const EXTENSION_ID = "abcdefghijklmnopabcdefghijklmnop";
const OTHER_ID = "ponmlkjihgfedcbaponmlkjihgfedcba";
const ORIGIN = `chrome-extension://${EXTENSION_ID}`;
const BASE = "/api/auth/extension-login";
const b64 = (bytes) => Buffer.from(bytes).toString("base64url");
const JSON_TYPE = { "content-type": "application/json" };

/** A fake MausBot: the installation, the verifier and the two challenges the real extension would hold. */
const fakeExtension = () => {
  const verifier = b64(randomBytes(32));
  return {
    installation: `mbx_${b64(randomBytes(16))}`,
    verifier,
    pkceChallenge: b64(createHash("sha256").update(verifier).digest()),
    grantChallenge: b64(randomBytes(32)),
  };
};
const startBody = (extension, extra = {}) => ({
  pkceChallenge: extension.pkceChallenge, pkceMethod: "S256", grantChallenge: extension.grantChallenge,
  installation: extension.installation, deviceName: "Fake Chrome", extensionVersion: "0.1.200", ...extra,
});
const grant = (extra = {}) => ({
  placeKey: "computer:desk", kind: "computer", name: "Desk", origin: "http://127.0.0.1:9", environmentId: "env-1",
  role: "owner", reach: "direct", exchange: { kind: "on-open" }, ...extra,
});

/** What differs by nature between two servers: ids, times, secrets, the version string. */
const SECRET = new Set(["token"]);
const MOVING = new Set(["id", "createdAt", "expiresAt", "lastSeenAt", "code", "version", "computerId", "cursor"]);
const norm = (value, key = "") => {
  // The environment's other capabilities (a move, a bot link) are the descriptor's own comparison; the extension's are ours.
  if (key === "environment" && value?.capabilities) return norm({ ...value, capabilities: { extension: value.capabilities.extension } });
  if (Array.isArray(value)) return value.map((item) => norm(item));
  if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([name, inner]) => [name, norm(inner, name)]));
  if (SECRET.has(key) && typeof value === "string") return "<token>";
  if (MOVING.has(key) && key !== "computerId" && value !== undefined) return `<${typeof value}>`;
  return value;
};

for (const [server, config] of Object.entries({ "one owner": SERVERS["one owner"], "two admins": SERVERS["two admins"] })) {
  test(`extension sign-in, ${server}`, { timeout: 900_000 }, async (t) => {
    const found = await callers(t, 3, { names: ["one"], config, keepSessions: true, nodeEnv: { OMB_EXTENSION_IDS: EXTENSION_ID }, rustEnv: { OMB_EXTENSION_IDS: EXTENSION_ID } });
    const urls = () => [found.live.live.node.url, found.live.live.rust.url];
    const send = (i, method, path, headers, body) => request(urls()[i], path, {
      method, headers, ...(body === undefined ? {} : { body: typeof body === "string" ? body : JSON.stringify(body) }),
    });
    const extensionHeaders = (extra = {}) => ({ origin: ORIGIN, ...JSON_TYPE, ...extra });
    const main = (i) => found.live.ownerHeaders(urls()[i]);
    const viewer = (i) => ({ ...main(i), "sec-fetch-site": "same-origin" });
    const both = async (label, method, path, headers, body) => {
      const [theirs, ours] = await Promise.all([0, 1].map((i) => send(i, method, path, headers(i), body === undefined ? undefined : typeof body === "function" ? body(i) : body)));
      assert.deepEqual(norm(ours), norm(theirs), label);
      return [theirs, ours];
    };
    const counts = { compared: 0 };
    const check = async (...args) => { counts.compared++; return both(...args); };

    // Who may start a sign-in: only a program that names MausBot's own origin, from this computer, with a well-formed body.
    const e0 = fakeExtension();
    for (const [label, headers, body] of [
      ["no origin", () => JSON_TYPE, startBody(e0)],
      ["a web page's origin", () => ({ ...JSON_TYPE, origin: "https://example.test" }), startBody(e0)],
      ["another extension's origin", () => ({ ...JSON_TYPE, origin: `chrome-extension://${OTHER_ID}` }), startBody(e0)],
      ["the extension's origin in capitals", () => ({ ...JSON_TYPE, origin: ORIGIN.toUpperCase().replace("CHROME-EXTENSION", "chrome-extension") }), startBody(e0)],
      ["no JSON content type", () => ({ origin: ORIGIN, "content-type": "text/plain" }), startBody(e0)],
      ["a form content type", () => ({ origin: ORIGIN, "content-type": "application/x-www-form-urlencoded" }), "a=b"],
      ["JSON with a charset", () => extensionHeaders({ "content-type": "application/json; charset=utf-8" }), startBody(fakeExtension())],
      ["through a proxy", () => extensionHeaders({ "x-forwarded-for": "10.0.0.2" }), startBody(e0)],
      ["from a name that is not this computer", () => extensionHeaders({ host: "example.test" }), startBody(e0)],
      ["from a look-alike host", () => extensionHeaders({ host: "localhost.example.test" }), startBody(e0)],
      ["a body that is not JSON", () => extensionHeaders(), "{"],
      ["an empty body", () => extensionHeaders(), ""],
      ["an array", () => extensionHeaders(), "[]"],
      ["a field too many", () => extensionHeaders(), startBody(e0, { extra: 1 })],
      ["a method other than S256", () => extensionHeaders(), startBody(e0, { pkceMethod: "plain" })],
      ["a short challenge", () => extensionHeaders(), startBody(e0, { pkceChallenge: "abc" })],
      ["a challenge with a bad letter", () => extensionHeaders(), startBody(e0, { grantChallenge: `${"a".repeat(42)}+` })],
      ["an installation with the wrong prefix", () => extensionHeaders(), startBody(e0, { installation: `mbq_${b64(randomBytes(16))}` })],
      ["an installation too long", () => extensionHeaders(), startBody(e0, { installation: `${e0.installation}A` })],
      ["no device name", () => extensionHeaders(), startBody(e0, { deviceName: "" })],
      ["a device name of 201 letters", () => extensionHeaders(), startBody(e0, { deviceName: "a".repeat(201) })],
      ["a version of four numbers", () => extensionHeaders(), startBody(e0, { extensionVersion: "1.2.3.4" })],
      ["a version with letters", () => extensionHeaders(), startBody(e0, { extensionVersion: "1.2.x" })],
      ["a version of ten digits", () => extensionHeaders(), startBody(e0, { extensionVersion: "1234567890.1.1" })],
    ]) await check(`start refused: ${label}`, "POST", BASE, headers, body);
    for (const method of ["GET", "PUT", "DELETE", "PATCH"]) await check(`${method} on the start route`, method, BASE, extensionHeaders, undefined);
    // Two of those were good starts (a charset after the type, and the origin in capitals): both servers hold them.
    const leftover = await check("what the table left waiting", "GET", BASE, main);
    assert.equal(leftover[0].body.requests.length, 2);
    for (let i = 0; i < 2; i++) {
      for (const request of leftover[i].body.requests) {
        const denied = await send(i, "POST", `${BASE}/${request.id}/deny`, { ...main(i), ...JSON_TYPE }, {});
        assert.equal(denied.status, 200);
      }
    }
    const listed = await check("nothing waiting", "GET", BASE, main);
    assert.deepEqual(listed[0].body, { requests: [] });

    // A started request: the code is shown to the person only, and who may see the list is the desktop app.
    const e1 = fakeExtension();
    const started = await check("start", "POST", BASE, extensionHeaders, startBody(e1, { deviceName: "  \u202eEvil\u0007 Chrome\u200e  " }));
    assert.equal(started[0].status, 201);
    const ids = started.map((one) => one.body.id);
    const codes = started.map((one) => one.body.code);
    for (const code of codes) assert.match(code, /^[2-9A-HJ-NP-Z]{4}-[2-9A-HJ-NP-Z]{4}$/);
    const idOf = (i) => ids[i];
    const waiting = await check("the waiting list for the desktop app", "GET", BASE, main);
    assert.equal(waiting[0].body.requests.length, 1);
    assert.equal(waiting[0].body.requests[0].deviceName, "Evil Chrome");
    assert.equal(Object.keys(waiting[0].body.requests[0]).includes("code"), false, "the matching code never leaves the server");
    await check("the waiting list for a browser page holding the owner token", "GET", BASE, viewer);
    for (const who of found.who) {
      if (who === "owner" || who === "bot-link sign-in") continue;
      const [theirs, ours] = await Promise.all([0, 1].map((i) => send(i, "GET", BASE, found.headers(who, i))));
      assert.equal(ours.status, theirs.status, `the list for ${who}`);
      assert.equal(theirs.status === 200, ["owner without origin", "browser page with owner token"].includes(who), `Node shows the list to ${who}`);
      assert.deepEqual(norm(ours.body)?.code ?? null, norm(theirs.body)?.code ?? null, `the list for ${who}`);
      counts.compared++;
    }

    // Collect: only the holder of the verifier, and nothing before the person answers.
    const collect = (extension, i, headers = extensionHeaders()) => send(i, "POST", `${BASE}/${idOf(i)}/collect`, headers, { verifier: extension.verifier });
    for (const [label, body, headers] of [
      ["the wrong verifier", { verifier: b64(randomBytes(32)) }, extensionHeaders()],
      ["a short verifier", { verifier: "abc" }, extensionHeaders()],
      ["a field too many", { verifier: e1.verifier, extra: 1 }, extensionHeaders()],
      ["no JSON content type", { verifier: e1.verifier }, { "content-type": "text/plain" }],
    ]) {
      const [theirs, ours] = await Promise.all([0, 1].map((i) => send(i, "POST", `${BASE}/${idOf(i)}/collect`, headers, body)));
      assert.deepEqual(norm(ours), norm(theirs), `collect: ${label}`);
      counts.compared++;
    }
    {
      const [theirs, ours] = await Promise.all([0, 1].map((i) => collect(e1, i)));
      assert.deepEqual(norm(ours), norm(theirs), "collect while waiting");
      assert.equal(theirs.status, 202);
      counts.compared++;
    }
    {
      const [theirs, ours] = await Promise.all([0, 1].map((i) => send(i, "POST", `${BASE}/${idOf(i)}/collect`, { "content-type": "application/json" }, { verifier: e1.verifier })));
      assert.deepEqual(norm(ours), norm(theirs), "collect with no origin still answers as the holder");
      counts.compared++;
    }

    // Allowing needs the code typed on the desktop card first, and the desktop app's own hand.
    const answerPath = (i, action) => `${BASE}/${idOf(i)}/${action}`;
    const answerBoth = async (label, action, headers, body) => {
      const pair = await Promise.all([0, 1].map((i) => send(i, "POST", answerPath(i, action), headers(i), typeof body === "function" ? body(i) : body)));
      assert.deepEqual(norm(pair[1]), norm(pair[0]), label);
      counts.compared++;
      return pair;
    };
    await answerBoth("allow before the code", "allow", (i) => ({ ...main(i), ...JSON_TYPE }), { grants: [], failed: [] });
    await answerBoth("allow by a browser page", "allow", (i) => ({ ...viewer(i), ...JSON_TYPE }), { grants: [], failed: [] });
    await answerBoth("confirm by a browser page", "confirm", (i) => ({ ...viewer(i), ...JSON_TYPE }), (i) => ({ code: codes[i] }));
    for (const who of found.who) {
      if (who.startsWith("owner") || who === "browser page with owner token" || who === "bot-link sign-in") continue;
      const pair = await Promise.all([0, 1].map((i) => send(i, "POST", answerPath(i, "confirm"), { ...found.headers(who, i), ...JSON_TYPE }, { code: codes[i] })));
      assert.equal(pair[1].status, pair[0].status, `confirm by ${who}`);
      // Node reads the companion mark only beside the companion's own token, so the owner's token with it still confirms.
      assert.equal(pair[0].status === 200, who === "companion", `confirm by ${who}`);
      counts.compared++;
    }
    await answerBoth("confirm with no code", "confirm", (i) => ({ ...main(i), ...JSON_TYPE }), {});
    await answerBoth("confirm with a field too many", "confirm", (i) => ({ ...main(i), ...JSON_TYPE }), (i) => ({ code: codes[i], extra: 1 }));
    await answerBoth("one wrong code", "confirm", (i) => ({ ...main(i), ...JSON_TYPE }), { code: "AAAA-BBBB" });
    await answerBoth("a second wrong code", "confirm", (i) => ({ ...main(i), ...JSON_TYPE }), { code: "x" });
    const right = (i) => ({ code: ` ${codes[i].toLowerCase().replace("-", " ")} ` });
    await answerBoth("the right code, spaced and in lower case", "confirm", (i) => ({ ...main(i), ...JSON_TYPE }), right);
    // A confirmed request is allowed only with well-formed grants.
    const allowing = (body, headers = (i) => ({ ...main(i), ...JSON_TYPE })) => answerBoth(`allow ${JSON.stringify(body).slice(0, 60)}`, "allow", headers, body);
    await allowing("not json");
    await allowing({});
    await allowing({ grants: [] });
    await allowing({ grants: [], failed: [], extra: 1 });
    await allowing({ grants: Array.from({ length: 65 }, () => grant()), failed: [] });
    await allowing({ grants: [grant({ extra: 1 })], failed: [] });
    await allowing({ grants: [grant({ kind: "other" })], failed: [] });
    await allowing({ grants: [grant({ placeKey: "no colon" })], failed: [] });
    await allowing({ grants: [grant({ origin: "not a url" })], failed: [] });
    await allowing({ grants: [grant({ exchange: { kind: "pair", code: "abc", expiresAt: 0 } })], failed: [] });
    await allowing({ grants: [grant({ exchange: { kind: "pair", code: "abc", expiresAt: 1.5 } })], failed: [] });
    await allowing({ grants: [grant({ exchange: { kind: "email", email: "a@b" } })], failed: [] });
    await allowing({ grants: [grant({ exchange: { kind: "email", email: "a..b@example.test" } })], failed: [] });
    await allowing({ grants: [grant({ exchange: { kind: "on-open", extra: 1 } })], failed: [] });
    await allowing({ grants: [], failed: [{ placeKey: "computer:desk", name: "Desk", reason: "never" }] });
    await allowing({ grants: [], failed: [], computerId: 5 });
    await allowing({ grants: [], failed: [], computerId: "" });
    await allowing({ grants: [], failed: [] }, (i) => ({ ...main(i), "content-type": "text/plain" }));
    const grants = [
      grant({ origin: "  http://127.0.0.1:9\n/x  ", color: "#fff", accountId: "acct" }),
      grant({ placeKey: "cloud:home", kind: "cloud", reach: "desktop", exchange: { kind: "pair", code: "ABCD", expiresAt: 1_900_000_000_000 } }),
      grant({ placeKey: "team:acme", kind: "team", role: "member", exchange: { kind: "email", email: "o'neil+x@mail.example.test" } }),
      grant({ placeKey: "workspace:w", kind: "workspace", exchange: { kind: "workspace", code: "WXYZ", expiresAt: 2e12 } }),
    ];
    const failed = [{ placeKey: "server:s", name: "Server", reason: "offline" }, { placeKey: "computer:old", name: "Old", reason: "needs-update" }];
    const allowed = await allowing({ grants, failed, computerId: "computer-1" });
    assert.equal(allowed[0].status, 200);
    // The request is answered once: a second answer finds nothing, and the list is empty again.
    await allowing({ grants: [], failed: [] });
    await answerBoth("deny after allow", "deny", (i) => ({ ...viewer(i), ...JSON_TYPE }), {});
    await check("the list after the answer", "GET", BASE, main);
    // Collect hands the session over once, to the holder of the verifier.
    const handed = await Promise.all([0, 1].map((i) => collect(e1, i)));
    assert.deepEqual(norm(handed[1]), norm(handed[0]), "collect after allow");
    assert.equal(handed[0].status, 200);
    assert.equal(handed[0].body.localSession.session.installation, e1.installation);
    assert.deepEqual(handed[0].body.localSession.session.scopes, ["admin", "client"]);
    assert.equal(handed[0].body.localSession.environment.capabilities.extension.bind, true);
    assert.equal(handed[1].body.grants[0].origin, "http://127.0.0.1:9/x", "the origin comes back trimmed and on one line");
    const again = await Promise.all([0, 1].map((i) => collect(e1, i)));
    assert.deepEqual(norm(again[1]), norm(again[0]), "a second collect");
    assert.equal(again[0].status, 404);
    counts.compared += 2;
    const tokens = handed.map((one) => one.body.localSession.token);
    const bearer = (i) => ({ authorization: `Bearer ${tokens[i]}` });

    // What the signed-in MausBot reaches: what a chat device reaches, never what makes a code, a key or a sign-in.
    for (const [label, method, path, body] of [
      ["the bots", "GET", "/api/bots?messages=0"],
      ["the sessions list", "GET", "/api/auth/sessions"],
      ["a pairing code", "POST", "/api/auth/pairing", { scopes: ["client"] }],
      ["the waiting sign-ins", "GET", BASE],
      ["removing a copy", "POST", `${BASE}/remove`, { installation: e1.installation }],
      ["allowing a sign-in", "POST", answerPath(0, "allow").replace(ids[0], "x".repeat(24)), { grants: [], failed: [] }],
    ]) {
      const pair = await Promise.all([0, 1].map((i) => send(i, method, path, { ...bearer(i), ...JSON_TYPE }, body)));
      assert.equal(pair[1].status, pair[0].status, `MausBot ${label}: ${JSON.stringify(pair[0].body)} / ${JSON.stringify(pair[1].body)}`);
      if (pair[0].status >= 400) assert.deepEqual(norm(pair[1].body), norm(pair[0].body), `MausBot ${label}`);
      counts.compared++;
    }
    // Renewing: only MausBot's own session, as a bearer, for its own installation.
    const renewal = (extension = e1, extra = {}) => ({
      installation: extension.installation, places: ["computer:desk"], pkceChallenge: extension.pkceChallenge, pkceMethod: "S256", grantChallenge: extension.grantChallenge, ...extra,
    });
    for (const [label, headers, body] of [
      ["the owner", (i) => ({ ...main(i), ...JSON_TYPE }), renewal()],
      ["a stranger's token", () => ({ authorization: "Bearer omb_sess_nope", ...JSON_TYPE }), renewal()],
      ["no sign-in", () => JSON_TYPE, renewal()],
      ["its own, not JSON", (i) => ({ ...bearer(i), "content-type": "text/plain" }), "x"],
      ["its own, a bad body", (i) => ({ ...bearer(i), ...JSON_TYPE }), { installation: e1.installation }],
      ["its own, no places", (i) => ({ ...bearer(i), ...JSON_TYPE }), renewal(e1, { places: [] })],
      ["its own, a bad place", (i) => ({ ...bearer(i), ...JSON_TYPE }), renewal(e1, { places: ["nope"] })],
      ["its own, another copy's installation", (i) => ({ ...bearer(i), ...JSON_TYPE }), renewal(fakeExtension())],
    ]) {
      const pair = await Promise.all([0, 1].map((i) => send(i, "POST", `${BASE}/renew`, headers(i), body)));
      assert.deepEqual(norm(pair[1]), norm(pair[0]), `renew by ${label}`);
      counts.compared++;
    }
    for (const who of ["admin phone", "chat phone", "revoked phone", "no sign-in", "browser page"]) {
      const pair = await Promise.all([0, 1].map((i) => send(i, "POST", `${BASE}/renew`, { ...found.headers(who, i), ...JSON_TYPE }, renewal())));
      assert.equal(pair[1].status, pair[0].status, `renew by ${who}`);
      counts.compared++;
    }

    // A refused renewal here is Rust's only difference: Node asks the desktop app to show the card; Rust has no way to.
    const renewed = await Promise.all([0, 1].map((i) => send(i, "POST", `${BASE}/renew`, { ...bearer(i), ...JSON_TYPE }, renewal())));
    assert.equal(renewed[0].status, 201, "Node opens a renewal for the desktop app");
    assert.equal(renewed[1].status, 503, "Rust answers that the desktop app is away and opens nothing");
    assert.equal(renewed[1].body.code, "extension_login_desktop_away");
    const lists = await Promise.all([0, 1].map((i) => send(i, "GET", BASE, main(i))));
    assert.deepEqual(lists.map((one) => one.body.requests.filter((request) => request.renew).length), [1, 0], "Node lists its renewal, Rust has none");
    assert.equal((await send(0, "POST", `${BASE}/${renewed[0].body.id}/deny`, { ...viewer(0), ...JSON_TYPE }, {})).status, 200);

    // Removing a copy ends its session at once, on a stream already open, and bars its codes until a new sign-in.
    const stream = (i) => fetch(urls()[i] + "/api/events", { headers: { accept: "text/event-stream", ...bearer(i) }, signal: AbortSignal.timeout(20_000) });
    const streams = await Promise.all([0, 1].map(stream));
    assert.equal(streams[1].status, streams[0].status, "a stream for MausBot's session");
    const open = streams[0].status === 200;
    const ended = [0, 1].map(async (i) => {
      if (!open) return "none";
      const reader = streams[i].body.getReader();
      for (;;) {
        const { done } = await reader.read();
        if (done) return "closed";
      }
    });
    for (const who of ["admin phone", "chat phone", "no sign-in", "browser page"]) {
      const pair = await Promise.all([0, 1].map((i) => send(i, "POST", `${BASE}/remove`, { ...found.headers(who, i), ...JSON_TYPE }, { installation: e1.installation })));
      assert.equal(pair[1].status, pair[0].status, `remove by ${who}`);
      assert.notEqual(pair[0].status, 200, `remove by ${who}`);
      counts.compared++;
    }
    await check("a remove by the browser page with the token", "POST", `${BASE}/remove`, (i) => ({ ...viewer(i), ...JSON_TYPE }), { installation: e1.installation });
    await check("a remove with a bad installation", "POST", `${BASE}/remove`, (i) => ({ ...main(i), ...JSON_TYPE }), { installation: "mbx_short" });
    const removed = await check("remove the copy", "POST", `${BASE}/remove`, (i) => ({ ...main(i), ...JSON_TYPE }), { installation: e1.installation });
    assert.deepEqual(removed[0].body, { ok: true, ended: 1 });
    const closed = await Promise.race([Promise.all(ended), new Promise((resolve) => setTimeout(() => resolve("still open"), 10_000))]);
    assert.deepEqual(closed, open ? ["closed", "closed"] : ["none", "none"], "the open stream ends when the copy is removed");
    for (const path of ["/api/bots?messages=0", BASE]) {
      const pair = await Promise.all([0, 1].map((i) => send(i, "GET", path, bearer(i))));
      assert.deepEqual(norm(pair[1]), norm(pair[0]), `the removed token on ${path}`);
      assert.equal(pair[0].status, 401);
      counts.compared++;
    }
    const removedAgain = await check("remove the same copy again", "POST", `${BASE}/remove`, (i) => ({ ...main(i), ...JSON_TYPE }), { installation: e1.installation });
    assert.deepEqual(removedAgain[0].body, { ok: true, ended: 0 });

    // A new sign-in of the removed copy is a fresh one: it lifts the removal.
    const startAgain = await check("start again after the removal", "POST", BASE, extensionHeaders, startBody(e1));
    assert.equal(startAgain[0].status, 201);
    const ids2 = startAgain.map((one) => one.body.id);
    // A start of the same copy cancels the waiting one; a different copy waits beside it, to two a source.
    const e2 = fakeExtension();
    const e3 = fakeExtension();
    const second = await check("a second copy waits beside it", "POST", BASE, extensionHeaders, startBody(e2));
    assert.equal(second[0].status, 201);
    await check("a third from the same source is too many", "POST", BASE, extensionHeaders, startBody(e3));
    const stale = await Promise.all([0, 1].map((i) => send(i, "POST", `${BASE}/${ids2[i]}/collect`, extensionHeaders(), { verifier: e1.verifier })));
    assert.deepEqual(norm(stale[1]), norm(stale[0]), "the still waiting request");
    const replaced = await check("the same copy starts again", "POST", BASE, extensionHeaders, startBody(e1));
    assert.equal(replaced[0].status, 201);
    const gone = await Promise.all([0, 1].map((i) => send(i, "POST", `${BASE}/${ids2[i]}/collect`, extensionHeaders(), { verifier: e1.verifier })));
    assert.deepEqual(norm(gone[1]), norm(gone[0]), "the replaced request is gone");
    assert.equal(gone[0].status, 404);
    const ids3 = replaced.map((one) => one.body.id);
    // Three wrong codes deny the request; the extension hears "denied" once.
    for (let wrong = 0; wrong < 3; wrong++) {
      const pair = await Promise.all([0, 1].map((i) => send(i, "POST", `${BASE}/${ids3[i]}/confirm`, { ...main(i), ...JSON_TYPE }, { code: `ZZZZ-ZZZ${wrong}` })));
      assert.deepEqual(norm(pair[1]), norm(pair[0]), `wrong code ${wrong + 1}`);
      counts.compared++;
    }
    const denied = await Promise.all([0, 1].map((i) => send(i, "POST", `${BASE}/${ids3[i]}/collect`, extensionHeaders(), { verifier: e1.verifier })));
    assert.deepEqual(norm(denied[1]), norm(denied[0]), "denied by three wrong codes");
    assert.equal(denied[0].status, 403);
    const deniedTwice = await Promise.all([0, 1].map((i) => send(i, "POST", `${BASE}/${ids3[i]}/collect`, extensionHeaders(), { verifier: e1.verifier })));
    assert.equal(deniedTwice[0].status, 404);
    assert.deepEqual(norm(deniedTwice[1]), norm(deniedTwice[0]));
    // A cancelled action: the person denies the second copy from the window, and it hears so.
    const ids4 = second.map((one) => one.body.id);
    const deny = await Promise.all([0, 1].map((i) => send(i, "POST", `${BASE}/${ids4[i]}/deny`, { ...viewer(i), ...JSON_TYPE }, {})));
    assert.deepEqual(norm(deny[1]), norm(deny[0]), "deny from the window");
    assert.equal(deny[0].status, 200);
    const heard = await Promise.all([0, 1].map((i) => send(i, "POST", `${BASE}/${ids4[i]}/collect`, extensionHeaders(), { verifier: e2.verifier })));
    assert.deepEqual(norm(heard[1]), norm(heard[0]), "the denied copy hears it");
    assert.equal(heard[0].status, 403);
    assert.equal(heard[0].body.state, "denied");

    // Restart: a signed-in copy stays signed in; a waiting request is gone.
    const signIn = async (extension) => {
      const made = await Promise.all([0, 1].map((i) => send(i, "POST", BASE, extensionHeaders(), startBody(extension))));
      const code = made.map((one) => one.body.code);
      const id = made.map((one) => one.body.id);
      for (const [action, body] of [["confirm", (i) => ({ code: code[i] })], ["allow", { grants: [], failed: [] }]]) {
        const pair = await Promise.all([0, 1].map((i) => send(i, "POST", `${BASE}/${id[i]}/${action}`, { ...main(i), ...JSON_TYPE }, typeof body === "function" ? body(i) : body)));
        assert.deepEqual([pair[0].status, pair[1].status], [200, 200], `${action} for a sign-in`);
      }
      const signed = await Promise.all([0, 1].map((i) => send(i, "POST", `${BASE}/${id[i]}/collect`, extensionHeaders(), { verifier: extension.verifier })));
      return signed.map((one) => one.body.localSession.token);
    };
    const e4 = fakeExtension();
    const e4Tokens = await signIn(e4);
    const e5 = fakeExtension();
    const waits = await Promise.all([0, 1].map((i) => send(i, "POST", BASE, extensionHeaders(), startBody(e5))));
    await found.live.reboot();
    const afterRestart = async (label, path, tokensOf) => {
      const pair = await Promise.all([0, 1].map((i) => send(i, "GET", path, { authorization: `Bearer ${tokensOf[i]}` })));
      assert.deepEqual(norm(pair[1]), norm(pair[0]), label);
      counts.compared++;
      return pair;
    };
    assert.equal((await afterRestart("the signed-in copy after a restart", "/api/bots?messages=0", e4Tokens))[0].status, 200);
    const lost = await Promise.all([0, 1].map((i) => send(i, "POST", `${BASE}/${waits[i].body.id}/collect`, extensionHeaders(), { verifier: e5.verifier })));
    assert.deepEqual(norm(lost[1]), norm(lost[0]), "a waiting request after a restart");
    assert.equal(lost[0].status, 404);
    const empty = await check("no waiting request after a restart", "GET", BASE, main);
    assert.deepEqual(empty[0].body, { requests: [] });
    const removedAfter = await check("remove after a restart", "POST", `${BASE}/remove`, (i) => ({ ...main(i), ...JSON_TYPE }), { installation: e4.installation });
    assert.equal(removedAfter[0].body.ended, 1);
    assert.equal((await afterRestart("a removal holds", "/api/bots?messages=0", e4Tokens))[0].status, 401);
    const barred = await Promise.all([0, 1].map((i) => send(i, "POST", `${BASE}/${waits[i].body.id}/collect`, extensionHeaders(), { verifier: e4.verifier })));
    assert.equal(barred[0].status, barred[1].status);
    // Each server opens the folder the other wrote.
    const e6 = fakeExtension();
    const e6Tokens = await signIn(e6);
    await found.live.cross();
    const nodeToken = [e6Tokens[0], e6Tokens[0]];
    const crossed = await Promise.all([1].map((i) => send(i, "GET", "/api/bots?messages=0", { authorization: `Bearer ${nodeToken[i]}` })));
    assert.equal(crossed[0].status, 200, "Rust takes a sign-in Node wrote");
    assert.ok(counts.compared > 100, `${counts.compared} comparisons`);
    t.diagnostic(`${counts.compared} answers compared, ${server}`);
    void ownerHeader;
  });
}
