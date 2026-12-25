import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { test } from "node:test";
import { callers, fetchBoth, view } from "./cloud-send-callers.mjs";

const secret = () => `k${randomBytes(12).toString("hex")}`;
const SECRETS = new Set();
const fresh = () => { const value = secret(); SECRETS.add(value); return value; };

const MODELS = "/api/media/models";
const IMAGE_PROVIDERS = ["openai", "xai", "gemini", "openrouter", "modelgo", "higgsfield", "custom"];
const VIDEO_PROVIDERS = ["openrouter", "gemini", "xai", "modelgo"];
const BODIES = [undefined, "{}", "null", "[]", "\"x\"", "{", "5", JSON.stringify({ provider: null }), JSON.stringify({ provider: "nope" }), JSON.stringify({ provider: 3 }),
  JSON.stringify({ provider: "openai", padding: "x".repeat(9000) }), JSON.stringify({ provider: "openai", extra: 1 })];

const SERVERS = {
  "nothing saved": () => ({}),
  "keys the check cannot reach with a network": () => ({ openai: { key: fresh() }, xai: { key: fresh() }, tts: { geminiKey: fresh() } }),
  "a custom address without a key": () => ({ imageGen: { provider: "custom", customUrl: "http://localhost:9/v1" }, videoGen: { provider: "gemini", model: "x/y" } }),
  "a custom address that is refused": () => ({ imageGen: { customUrl: "http://example.com/v1", customApiKey: "" }, videoGen: { provider: "xai" } }),
};

function leaked(answer) {
  const text = `${JSON.stringify(answer.headers)}${answer.bytes.toString("utf8")}`;
  for (const value of SECRETS) assert.ok(!text.includes(value), "a key was echoed");
}

for (const format of [2, 3]) {
  for (const [server, config] of Object.entries(SERVERS)) {
    test(`media settings routes match pinned Node on format ${format}: ${server}`, { skip: process.platform === "win32", timeout: 600_000 }, async (t) => {
      const found = await callers(t, format, { names: ["one"], config });
      const gaps = [];
      let compared = 0;
      const rustOnly = { ...found, sides: [found.sides[1]], headers: (name) => found.headers(name, 1) };
      const ask = async (caller, method, path, body, { network = false } = {}) => {
        const [ours] = await fetchBoth(rustOnly, caller, method, path, body);
        leaked(ours);
        if (ours.status === 501 && network) { gaps.push(`${caller} ${method} ${path} ${body ?? ""}`.slice(0, 120)); return; }
        const [theirs, again] = await fetchBoth(found, caller, method, path, body);
        leaked(theirs);
        assert.deepEqual(view(found.sides[1], again), view(found.sides[0], theirs), `${caller} ${method} ${path} ${String(body).slice(0, 80)}`);
        compared += 1;
      };
      for (const caller of found.who) {
        await ask(caller, "GET", MODELS, undefined, { network: true });
        for (const path of ["/api/images/openrouter-models", "/api/images/modelgo-models", "/api/videos/models"]) {
          const [ours] = await fetchBoth(rustOnly, caller, "GET", path);
          const refused = ours.status !== 501;
          if (refused) await ask(caller, "GET", path);
          else gaps.push(`${caller} GET ${path}`);
        }
        for (const body of BODIES) {
          for (const provider of [...IMAGE_PROVIDERS]) await ask(caller, "POST", "/api/images/test", body ?? JSON.stringify({ provider }), { network: true });
          for (const provider of [undefined, ...VIDEO_PROVIDERS]) await ask(caller, "POST", "/api/videos/test", body ?? JSON.stringify(provider ? { provider } : {}), { network: true });
        }
        for (const [method, path] of [["POST", MODELS], ["GET", "/api/images/test"], ["GET", "/api/videos/test"], ["POST", "/api/images/x"], ["DELETE", "/api/videos/test"], ["PUT", "/api/images/openrouter-models"], ["GET", "/api/images/"]]) {
          await ask(caller, method, path, method === "GET" ? undefined : "{}");
        }
      }
      assert.ok(compared > 200, `compared ${compared}`);
      console.log(`format ${format} ${server}: compared ${compared}, answered 501 without network ${gaps.length}`);
    });
  }
}
