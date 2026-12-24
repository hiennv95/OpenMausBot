import assert from "node:assert/strict";
import { mkdir, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { SERVERS, callers, fetchBoth, view } from "./cloud-send-callers.mjs";
import { firstDiff } from "./move-manifest-rig.mjs";

const CHANGES = "/api/cloud-send/changes";
const NAMES = ["lead", "beta", "gamma", "delta", "eps", "zeta", "eta", "theta", "iota", "kappa", "lambda", "mu"];
const DAY = 24 * 60 * 60_000;

const arrange = `
  store.patchBot(bots.lead, { chiefOfStaff: true, section: "Sales", managedSections: ["Ops", " Ops "], soul: "Hand to @Beta, then (@Mu) and @Lambda but not x@Eta or @Gammas or /@Zeta.", cwd: "/work/lead" });
  store.patchBot(bots.beta, { section: "Sales" });
  store.patchBot(bots.gamma, { section: "Ops", cwd: " /work/shared " });
  store.patchBot(bots.delta, { section: "Sales", hidden: true });
  store.patchBot(bots.eps, { section: "Sales", movedTo: { state: "moved", to: { id: "my-cloud", name: "My Cloud" }, at: 1 } });
  store.patchBot(bots.zeta, { section: "Ops" });
  store.patchBot(bots.iota, { modelSelection: { instanceId: "ollama-box", model: "m" }, cwd: "/work/shared" });
  store.patchBot(bots.kappa, { modelSelection: { instanceId: "named-box", model: "m" } });
  store.patchBot(bots.lambda, { name: "Lambda", modelSelection: { instanceId: "studio", model: "m" } });
  store.patchBot(bots.mu, { name: "Mu", modelSelection: { instanceId: "far", model: "m" }, soul: "Ask @Lead and @Eta.", cwd: "   " });
  const opened = (by, at) => ({ kind: "work", botId: by, name: "x", threadId: "t-" + at, at });
  store.createTask(bots.eta, "from lead", true, undefined, opened(bots.lead, Date.now() - 3600000));
  store.createTask(bots.theta, "old from lead", true, undefined, opened(bots.lead, Date.now() - ${40 * DAY}));
  store.createTask(bots.mu, "from kappa", true, undefined, opened(bots.kappa, Date.now() - 60000));
`;

const config = () => ({
  instances: {
    claude: { driver: "claudeAgent", config: { cli: "/nowhere/claude", tools: [] } },
    "ollama-box": { driver: "openaiCompatible", config: { url: "http://localhost:11434/v1", catalog: "ollama" } },
    "named-box": { driver: "openaiCompatible", displayName: "  Home box ", config: { url: "http://192.168.1.5:8000/v1", catalog: "other" } },
    studio: { driver: "openaiCompatible", config: { url: "http://10.0.0.2:1234/v1", catalog: "lmstudio" } },
    far: { driver: "openaiCompatible", config: { url: "https://api.example.com/v1", catalog: "ollama" } },
  },
});

function asker(found) {
  return async (caller, method, path, body, label = "") => {
    const [theirs, ours] = await fetchBoth(found, caller, method, path, body);
    const [want, got] = [view(found.sides[0], theirs), view(found.sides[1], ours)];
    assert.deepEqual(got, want, `${caller} ${method} ${path} ${label} ${firstDiff(got, want)}`);
    return want;
  };
}

for (const format of [2, 3]) for (const [server, shape] of Object.entries(SERVERS)) {
  test(`what moving bots changes, format ${format}, ${server}`, { timeout: 1_200_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange, config: (ids) => ({ ...shape(ids), ...config() }) });
    const ask = asker(found);
    const ids = found.live.ids;
    const choose = (...names) => `${CHANGES}?bots=${names.map((name) => ids[name]).join(",")}`;

    await t.test("every kind of caller is answered alike, on every method", async () => {
      for (const caller of found.who) {
        for (const path of [CHANGES, `${CHANGES}?bots=nobody`, choose("lead")]) await ask(caller, "GET", path);
        for (const method of ["POST", "PUT", "PATCH", "DELETE"]) await ask(caller, method, choose("lead"), "{}");
      }
    });

    if (server !== "one owner") return;

    await t.test("the facts of each choice", async () => {
      const seen = [];
      for (const names of [["lead"], ["beta"], ["gamma"], ["lead", "gamma"], ["lead", "beta", "gamma", "delta", "eps", "zeta", "eta"], ["eta"], ["theta"], ["mu"], ["delta"], ["eps"],
        ["iota"], ["kappa"], ["lambda"], ["mu", "lambda"], ["iota", "gamma", "lead"], ["lead", "lead"]]) seen.push((await ask("owner", "GET", choose(...names), undefined, names.join())).body);
      const [lead, , , both] = seen;
      assert.deepEqual(lead.facts.paths, ["/work/lead"]);
      assert.ok(lead.facts.teammates.length > 0, "a chief and its mentions name teammates");
      assert.deepEqual([...both.facts.paths].sort(), ["/work/lead", "/work/shared"]);
      assert.ok(seen.some((body) => body.facts.engine === "Ollama") && seen.some((body) => body.facts.engine === "Home box") && seen.some((body) => body.facts.engine === "LM Studio"));
    });

    await t.test("which ids are read: the first five hundred that are well formed", async () => {
      const many = Array.from({ length: 600 }, (_, index) => `x${index}`);
      await ask("owner", "GET", `${CHANGES}?bots=${[...many.slice(0, 499), ids.lead, ids.beta].join(",")}`);
      await ask("owner", "GET", `${CHANGES}?bots=${[...many.slice(0, 500), ids.lead].join(",")}`);
      for (const bots of ["", ",,", "a b", `${ids.lead},${"z".repeat(129)}`, `${"z".repeat(128)},${ids.beta}`, `%00,${ids.lead}`, `${ids.lead};${ids.beta}`, `é,${ids.beta}`]) await ask("owner", "GET", `${CHANGES}?bots=${encodeURIComponent(bots)}`, undefined, bots);
      await ask("owner", "GET", `${CHANGES}?bots=${ids.lead}&bots=${ids.beta}`);
      await ask("owner", "GET", `${CHANGES}?bots`);
    });

    await t.test("a move scope changes nothing here, a token that is gone is a conflict", async () => {
      await ask("owner", "GET", `${CHANGES}?scope=no-such-token&bots=${ids.lead}`);
      const tokens = [];
      for (const [index, side] of found.sides.entries()) tokens.push((await found.ask(side, index, "owner", "POST", "/api/cloud-send/scope", JSON.stringify({ v: 1, bots: [ids.lead] }))).body.scope);
      const [theirs, ours] = await Promise.all(found.sides.map((side, index) => found.ask(side, index, "owner", "GET", `${CHANGES}?scope=${tokens[index]}&bots=${ids.lead}`)));
      assert.equal(theirs.status, 200);
      assert.deepEqual(ours.body, theirs.body);
    });

    await t.test("what Rust does not keep is refused whole where a file of it holds something", async () => {
      const [lone] = [ids.beta];
      const root = found.sides[1].dir;
      const node = found.sides[0].dir;
      for (const dir of [root, node]) await mkdir(join(dir, "skill-state", lone), { recursive: true });
      await writeFile(join(root, "skill-state", lone, "skills.json"), "{}");
      await writeFile(join(node, "skill-state", lone, "skills.json"), "{}");
      const [, ours] = await fetchBoth(found, "owner", "GET", choose("beta"));
      assert.equal(ours.status, 501);
      const [, other] = await fetchBoth(found, "owner", "GET", choose("lead"));
      assert.equal(other.status, 200, "a bot with no skill kept is still answered");
    });
  });
}

for (const format of [2, 3]) {
  test(`a connector in the settings, format ${format}`, { timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange, config: () => ({ ...config(), mcpServers: { files: { command: "/usr/local/bin/mcp-files", args: [] }, hosted: { url: "https://mcp.example.com/x" } } }) });
    const [theirs, ours] = await fetchBoth(found, "owner", "GET", `${CHANGES}?bots=${found.live.ids.lead}`);
    assert.equal(theirs.status, 200);
    assert.ok(JSON.parse(theirs.bytes.toString()).facts.tools.length >= 0);
    assert.equal(ours.status, 501, "Rust does not run connectors and does not say there are none");
  });
}
