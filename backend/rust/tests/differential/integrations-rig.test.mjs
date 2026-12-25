// The stand-in's four modes, the redirect map's refusals and the comparison's redaction, without either server.
import assert from "node:assert/strict";
import { test } from "node:test";
import { writeFileSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { assertNoSecrets, assertSameRequests, carries, fakeService, fakeToken, fixtureBinary, FIXTURE_ONLY_NAMES, redirectMap, releaseBinary, rustRedirectEnv, REDIRECT_ENV, sanitizedRequest, redactor } from "./integrations-rig.mjs";

const ask = (url, init) => fetch(url, { ...init, signal: AbortSignal.timeout(5_000) });

test("the stand-in answers its handlers, refuses as a provider does, and goes offline on its held port", async (t) => {
  const token = fakeToken("netlify");
  const fake = await fakeService({
    "GET /api/v1/sites": { status: 200, body: [{ id: "a" }] },
    "DELETE /api/v1/sites/a": (request) => ({ status: request.headers.authorization === `Bearer ${token}` ? 204 : 401 }),
    "GET /search?q=1": { status: 200, body: "query", headers: { "content-type": "text/plain" } },
  });
  t.after(() => fake.close());
  assert.match(fake.url, /^http:\/\/127\.0\.0\.1:\d+$/);

  const listed = await ask(`${fake.url}/api/v1/sites`, { headers: { authorization: `Bearer ${token}` } });
  assert.deepEqual([listed.status, await listed.json()], [200, [{ id: "a" }]]);
  assert.equal((await ask(`${fake.url}/api/v1/sites/a`, { method: "DELETE", headers: { authorization: `Bearer ${token}` } })).status, 204);
  assert.equal(await (await ask(`${fake.url}/search?q=1`)).text(), "query");
  assert.equal((await ask(`${fake.url}/nowhere`, { method: "POST", body: "x=1", headers: { "content-type": "application/x-www-form-urlencoded" } })).status, 404);
  assert.deepEqual(fake.requests.map(({ method, path, body }) => [method, path, body]), [
    ["GET", "/api/v1/sites", ""], ["DELETE", "/api/v1/sites/a", ""], ["GET", "/search?q=1", ""], ["POST", "/nowhere", "x=1"],
  ]);

  fake.mode("forbidden");
  const forbidden = await ask(`${fake.url}/api/v1/sites`);
  assert.equal(forbidden.status, 403);
  assert.equal((await forbidden.json()).error, "forbidden");

  fake.mode("expired");
  const expired = await ask(`${fake.url}/api/v1/sites`);
  assert.equal(expired.status, 401);
  assert.match(expired.headers.get("www-authenticate"), /invalid_token/);
  assert.equal((await expired.json()).error, "invalid_token");

  fake.mode("offline");
  const recorded = fake.requests.length;
  await assert.rejects(ask(`${fake.url}/api/v1/sites`), TypeError);
  assert.equal(fake.requests.length, recorded, "an offline stand-in reads no request");

  fake.mode("ok");
  assert.equal((await ask(`${fake.url}/api/v1/sites`)).status, 200, "the port was held while offline");
  assert.throws(() => fake.mode("slow"), /unknown stand-in mode/);
});

test("a service's own refusal bodies replace the defaults", async (t) => {
  const fake = await fakeService({}, { refusals: { forbidden: { status: 403, body: { message: "Bad credentials", documentation_url: "https://docs.github.com/rest" } } } });
  t.after(() => fake.close());
  fake.mode("forbidden");
  assert.deepEqual(await (await ask(fake.url)).json(), { message: "Bad credentials", documentation_url: "https://docs.github.com/rest" });
});

test("a redirect goes only to plain http on this computer", () => {
  assert.deepEqual(redirectMap({ "api.netlify.com": "http://127.0.0.1:4100", "*.googleapis.com": { url: "http://127.0.0.1:4200" } }),
    { "api.netlify.com": "http://127.0.0.1:4100", "*.googleapis.com": "http://127.0.0.1:4200" });
  assert.deepEqual(Object.keys(rustRedirectEnv({ "api.x.com": "http://127.0.0.1:1" })), [REDIRECT_ENV]);
  for (const [host, target] of [["api.github.com", "https://127.0.0.1:1"], ["api.github.com", "http://10.0.0.2:80"], ["api.github.com", "http://127.0.0.1:1/x"],
    ["api.github.com", "http://127.0.0.1"], ["api.github.com", "http://localhost:1"], ["api.github.com", "http://[::1]:1"],
    ["localhost", "http://127.0.0.1:1"], ["API.github.com", "http://127.0.0.1:1"]]) {
    assert.throws(() => redirectMap({ [host]: target }), /refused redirect/, `${host} -> ${target}`);
  }
});

test("compared requests carry placeholders, never the tokens", () => {
  const access = fakeToken("access"), refresh = fakeToken("refresh"), other = "ghp_" + "x".repeat(36);
  const sent = (authorization, refreshToken) => ({
    method: "POST", path: `/token?code=${refresh}`,
    headers: { authorization: `Bearer ${authorization}`, "content-type": "application/x-www-form-urlencoded", "user-agent": "node", "x-github-api-version": "2022-11-28" },
    body: new URLSearchParams({ grant_type: "refresh_token", refresh_token: refreshToken }).toString(),
  });
  const shaped = sanitizedRequest(sent(access, refresh), { redact: redactor([access, refresh]) });
  assert.deepEqual(shaped.headers, { authorization: "Bearer <secret0>", "content-type": "application/x-www-form-urlencoded", "x-github-api-version": "2022-11-28" });
  assert.equal(shaped.path, "/token?code=<secret1>");
  assert.deepEqual(shaped.body, { form: [["grant_type", "refresh_token"], ["refresh_token", "<secret1>"]] });

  assertSameRequests("same", [sent(access, refresh)], [sent(access, refresh)], { secrets: [access, refresh] });
  const differs = (() => {
    try {
      assertSameRequests("differs", [sent(access, refresh)], [sent(other, refresh)], { secrets: [access, refresh] });
    } catch (error) {
      return error;
    }
  })();
  assert.ok(differs, "a different token is a difference");
  for (const secret of [access, refresh, other]) assert.ok(!differs.message.includes(secret), "the failure names no token");
  assert.match(differs.message, /<unknown:[0-9a-f]{8}>/);

  assertNoSecrets("clean", "nothing here", [access]);
  assert.throws(() => assertNoSecrets("leak", `answer ${access}`, [access]), (error) => !error.message.includes(access));
});

test("only a contract-fixture build carries the names that point requests at a stand-in", () => {
  const release = releaseBinary();
  for (const name of FIXTURE_ONLY_NAMES) assert.ok(!carries(release, name), `${release} must not read ${name}`);
  if (process.env.OMB_RUST_FIXTURE_BIN) assert.ok(carries(process.env.OMB_RUST_FIXTURE_BIN, REDIRECT_ENV), `a fixture build reads ${REDIRECT_ENV}`);
});

test("a binary without the names a stand-in test relies on stops that test", () => {
  const dir = mkdtempSync(join(tmpdir(), "omb-fixture-bin-"));
  const saved = process.env.OMB_RUST_FIXTURE_BIN;
  try {
    const plain = join(dir, "plain");
    writeFileSync(plain, "no names in here");
    process.env.OMB_RUST_FIXTURE_BIN = plain;
    assert.throws(() => fixtureBinary(), /not a contract-fixture build/);
    const marked = join(dir, "marked");
    writeFileSync(marked, `xx${REDIRECT_ENV}xx`);
    process.env.OMB_RUST_FIXTURE_BIN = marked;
    assert.equal(fixtureBinary(), marked);
    assert.throws(() => fixtureBinary("OMB_TEST_GITHUB_API"), /does not read OMB_TEST_GITHUB_API/);
    delete process.env.OMB_RUST_FIXTURE_BIN;
    assert.throws(() => fixtureBinary(), /OMB_RUST_FIXTURE_BIN must name/);
  } finally {
    if (saved === undefined) delete process.env.OMB_RUST_FIXTURE_BIN;
    else process.env.OMB_RUST_FIXTURE_BIN = saved;
    rmSync(dir, { recursive: true, force: true });
  }
});
