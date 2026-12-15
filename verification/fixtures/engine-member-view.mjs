import { importUpstream } from "../upstream-source.mjs";

const { createInstanceRoutes } = await importUpstream("server/routes/instances.ts");
const described = [
  {
    instanceId: "claude", driverKind: "claudeAgent", displayName: "Work",
    icon: "/api/provider-icons/work", access: "subscription",
    models: { default: "claude-fixture", options: [{ id: "claude-fixture", label: "Fixture", effortLevels: ["low"] }] },
    capabilities: { localComputerMcp: "full-access", modelVariants: false },
    snapshot: {
      state: "available", authenticated: true, reason: "settings-private reason",
      account: { email: "operator@example.invalid" },
      warning: { title: "settings-private warning", command: "settings-private command" },
      version: "1.2.3", billing: "subscription",
    },
    cli: "/fixture/settings-private/claude",
    cliCandidates: ["/fixture/settings-private/claude"],
    endpoint: "https://settings-private.example.invalid",
    authentication: { method: "settings-private method" },
    install: { signInCommand: "settings-private command" },
    claudeAccount: { configDir: "/fixture/settings-private/config" },
    apiKey: "settings-private fixture",
  },
  {
    instanceId: "personal", driverKind: "claudeAgent", displayName: "Personal",
    ownSignIn: true, authentication: { method: "browser" },
    snapshot: { state: "available", authenticated: false, account: { email: "operator@example.invalid" } },
    models: { default: "", options: [] }, readOnly: false,
  },
  {
    instanceId: "unverified", driverKind: "codex", displayName: "Unverified",
    ownSignIn: false, authentication: { method: "settings-private method" },
    icon: "", access: null, capabilities: {},
    models: { default: "", options: [] }, snapshot: { state: "unavailable", authenticated: "false" },
  },
  {
    instanceId: "pending", driverKind: "codex", displayName: "Pending",
    ownSignIn: true, authentication: null, snapshot: null,
  },
];

const route = createInstanceRoutes({
  cfg: {},
  describeInstances: async () => described,
  registry: { forgetSnapshots: () => { throw Error("client must not rescan"); } },
  hostedModels: false,
  env: {},
  teamHomes: () => false,
});
const url = new URL("http://127.0.0.1/api/instances?fresh=1");
const [status, response] = await route({
  req: { headers: {} }, res: {}, url, path: url.pathname, method: "GET",
  auth: { kind: "session", scopes: ["client"] },
  json: (_res, code, body) => [code, body],
});
if (status !== 200 || response.claudeSignIn !== "in-app") throw Error("unexpected pinned client response");
process.stdout.write(JSON.stringify({ described, expected: response.instances }));
