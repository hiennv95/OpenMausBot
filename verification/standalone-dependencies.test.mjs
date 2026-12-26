import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { describe, it } from "node:test";
import { lockedDependents, repository, rustModules, scanElectron, scanRust } from "./standalone-dependencies.mjs";

const R = "backend/rust/src/";

/** Every process the default release build can start. `node`: whether the launch can need a Node.js the person
 * installed. "engine": only when the engine CLI on PATH is itself a Node script (an npm install). */
const SPAWNS = [
  { file: "chat_api/mcp.rs", argument: "&server.command", runs: "configured MCP stdio server for API engines", node: "engine" },
  { file: "memory/upkeep.rs", argument: "program", runs: "configured engine for memory upkeep", node: "engine" },
  { file: "acp/run.rs", argument: "&prepared.program", runs: "configured ACP or Pi engine for a turn", node: "engine" },
  { file: "codex/login.rs", argument: "cli", count: 2, runs: "Codex CLI, sign-in and status", node: "engine" },
  { file: "codex/run.rs", argument: "cli", runs: "Codex CLI app-server for a turn", node: "engine" },
  { file: "codex/warm.rs", argument: "\"/usr/sbin/sysctl\"", runs: "sysctl hw.memsize for the Codex process pool", node: "never" },
  { file: "engine/claude_invocation/probe.rs", argument: "path", runs: "Claude CLI --version and catalog probe", node: "engine" },
  { file: "engine/claude_invocation.rs", argument: "&self.program", runs: "Claude CLI for a turn (OMB_CLAUDE_DISPATCH=1)", node: "engine" },
  { file: "engine/droid_catalog.rs", argument: "cli", runs: "Droid CLI model list", node: "engine" },
  { file: "engine/hermes_catalog.rs", argument: "program", runs: "Hermes ACP command the person configured", node: "engine" },
  { file: "engine/pi_catalog.rs", argument: "cli", runs: "Pi CLI model list", node: "engine" },
  { file: "engine/probe_process.rs", argument: "ps", runs: "/bin/ps, turn timing", node: "never" },
  { file: "engine/probe_process.rs", argument: "PS", runs: "/bin/ps, probe tree", node: "never" },
  { file: "engine/seatbelt.rs", argument: "SANDBOX_EXEC", runs: "/usr/bin/sandbox-exec around an engine", node: "never" },
  { file: "harness_mcp/phone.rs", argument: "&adb", runs: "adb (OMB_ADB_PATH or bundled platform tools)", node: "never" },
  { file: "launch_timings.rs", argument: "\"/usr/sbin/sysctl\"", runs: "sysctl, launch timings", node: "never" },
  { file: "settings_status.rs", argument: "\"/usr/sbin/sysctl\"", runs: "sysctl, settings status", node: "never" },
  { file: "workspace/provider_startup.rs", argument: "cli", count: 2, runs: "engine CLIs at startup (version, catalog)", node: "engine" },
  { file: "workspace/provider_startup/codex_lists.rs", argument: "&cli", runs: "native Codex CLI app-server for the instance's model list", node: "engine" },
  { file: "workspace/share/template_export.rs", argument: "\"/usr/bin/id\"", runs: "id, template export", node: "never" },
  { file: "workspace_lease.rs", argument: "path", runs: "sysctl and ioreg, machine id (macOS)", node: "never" },
];

/** Every socket and HTTP or TLS client in the default release build, with where it can reach. */
const NETWORK = [
  { file: "chat_api/http.rs", kind: "tcp-connect", to: "configured HTTP API engine" },
  { file: "chat_api/http.rs", kind: "tls-client", to: "same, over verified TLS" },
  { file: "chat_api/http.rs", kind: "http-client", to: "same" },
  { file: "engine/egress.rs", kind: "tcp-listen", to: "loopback with per-proxy authorization" },
  { file: "media_http.rs", kind: "tcp-connect", to: "configured media provider" },
  { file: "media_http.rs", kind: "http-client", to: "same" },
  { file: "bot_link/dial.rs", kind: "tcp-connect", to: "paired bot link address or the ChatGPT plan model list at api.openai.com" },
  { file: "bot_link/dial.rs", kind: "tls-client", to: "same, verified against webpki-roots" },
  { file: "bot_link/dial.rs", kind: "http-client", to: "same" },
  { file: "claude_hook.rs", kind: "tcp-connect", to: "127.0.0.1 hook URL only" },
  { file: "claude_hook.rs", kind: "http-client", to: "127.0.0.1 hook URL only" },
  { file: "companion_host.rs", kind: "tcp-listen", to: "OMB_COMPANION_LAN, private or link-local IPv4 only" },
  { file: "email/wire.rs", kind: "tcp-connect", to: "IMAP/SMTP servers the person typed or that discovery found (email)" },
  { file: "email/wire.rs", kind: "tls-client", to: "same, verified against webpki-roots; STARTTLS refused means nothing is sent" },
  { file: "engine/egress.rs", kind: "name-lookup", to: "a DNS name allowed by this bot's CONNECT policy" },
  { file: "engine/egress.rs", kind: "tcp-connect", to: "only checked addresses and ports of that policy, including literal IPs" },
  { file: "engine/local_hosts.rs", kind: "tcp-connect", to: "127.0.0.1 local model servers" },
  { file: "engine/local_hosts.rs", kind: "http-client", to: "127.0.0.1 local model servers" },
  { file: "harness_mcp/agents_call.rs", kind: "tcp-connect", to: "OMB_HARNESS_URL, loopback only" },
  { file: "harness_mcp/agents_call.rs", kind: "http-client", to: "OMB_HARNESS_URL, loopback only" },
  { file: "harness_mcp/phone.rs", kind: "tcp-connect", to: "127.0.0.1 harness" },
  { file: "harness_mcp/phone.rs", kind: "http-client", to: "127.0.0.1 harness" },
  { file: "harness_mcp/proxy.rs", kind: "tcp-connect", to: "OMB_HARNESS_URL, loopback only" },
  { file: "harness_mcp/proxy.rs", kind: "http-client", to: "OMB_HARNESS_URL, loopback only" },
  { file: "main.rs", kind: "tcp-listen", to: "127.0.0.1:OMB_PORT" },
  { file: "mcp_oauth/form.rs", kind: "tcp-connect", to: "token and revoke endpoints of a connector the person added (MCP OAuth); http only to this computer" },
  { file: "mcp_oauth/form.rs", kind: "tls-client", to: "same, verified against webpki-roots" },
  { file: "mcp_oauth/form.rs", kind: "http-client", to: "same" },
  { file: "phone_push/relay.rs", kind: "tcp-connect", to: "phone push control plane with an installation credential, HTTPS or loopback HTTP" },
  { file: "phone_push/relay.rs", kind: "http-client", to: "same, no redirect followed" },
  { file: "workspace/integration_http.rs", kind: "tcp-connect", to: "Netlify API and mail autoconfig (published pages, email); contract-fixture build maps them to 127.0.0.1 stand-ins" },
  { file: "workspace/integration_http.rs", kind: "tls-client", to: "same, verified against webpki-roots; no redirect followed" },
  { file: "workspace/integration_http.rs", kind: "http-client", to: "same" },
  { file: "workspace/outbound.rs", kind: "tcp-connect", to: "GitHub API (sign-in check) and the revoke endpoint saved with a Google sign-in; http only to this computer" },
  { file: "workspace/outbound.rs", kind: "tls-client", to: "same, verified against webpki-roots; no redirect followed" },
  { file: "workspace/outbound.rs", kind: "http-client", to: "same" },
  { file: "workspace/share/github_link/exchange.rs", kind: "tcp-connect", to: "raw.githubusercontent.com:443 only (GitHub link import), no redirect followed, no token" },
  { file: "workspace/share/github_link/exchange.rs", kind: "tls-client", to: "same, verified against webpki-roots" },
  { file: "workspace/share/github_link/exchange.rs", kind: "http-client", to: "same" },
  { file: "workspace/webhooks.rs", kind: "tcp-listen", to: "127.0.0.1 webhook receiver" },
  { file: "workspace/x_connector.rs", kind: "tcp-connect", to: "OMB_CLOUD_X_URL test relay, 127.0.0.1 only" },
  { file: "workspace/x_connector.rs", kind: "http-client", to: "same" },
];

/** External hosts written in the default release build. Only those whose `why` says "asked" are contacted, by a client
 * declared in NETWORK; the rest are a label, a pattern, a value written into a config or compared with a saved one. */
const RUST_HOSTS = [
  { file: "chat_api/provider.rs", host: "openrouter.ai", why: "configured API engine" },
  { file: "chat_api/provider.rs", host: "api.minimax.io", why: "configured API engine" },
  { file: "chat_api/provider.rs", host: "api.minimaxi.com", why: "configured API engine" },
  { file: "chat_api/provider.rs", host: "api.x.ai", why: "configured API engine" },
  { file: "chat_api/provider.rs", host: "api.groq.com", why: "configured API engine" },
  { file: "chat_api/provider.rs", host: "api.cerebras.ai", why: "configured API engine" },
  { file: "chat_api/provider.rs", host: "api.mistral.ai", why: "configured API engine" },
  { file: "chat_api/provider.rs", host: "api.meta.ai", why: "configured API engine" },
  { file: "chat_api/provider.rs", host: "api.modelgo.ai", why: "configured API engine" },
  { file: "chat_api/provider.rs", host: "llm.eu.greenference.com", why: "configured API engine" },
  { file: "speech.rs", host: "api.elevenlabs.io", why: "configured speech provider" },
  { file: "speech.rs", host: "api.deepseek.com", why: "configured speech provider" },
  { file: "speech.rs", host: "generativelanguage.googleapis.com", why: "configured speech provider" },
  { file: "speech.rs", host: "api.x.ai", why: "configured speech provider" },
  { file: "speech.rs", host: "api.fish.audio", why: "configured speech provider" },
  { file: "icloud_calendar/caldav.rs", host: "caldav.icloud.com", why: "iCloud Calendar service" },
  { file: "workspace/postiz.rs", host: "api.postiz.com", why: "Postiz key check" },
  { file: "icloud_calendar/caldav.rs", host: "apple.com", why: "iCalendar XML namespace" },
  { file: "announcements.rs", host: "raw.githubusercontent.com", count: 4, why: "Node's feed URLs; Rust never fetches them" },
  { file: "community_catalog.rs", host: "github.com", why: "repositoryUrl label of the bundled catalog" },
  { file: "data/chart.rs", host: "vega.github.io", why: "Vega-Lite $schema value" },
  { file: "email/discover.rs", host: "autoconfig.thunderbird.net", why: "asked: Thunderbird's mail settings list (Node's email discovery)" },
  { file: "email/rules.rs", host: "myaccount.google.com", why: "app password link shown to the person" },
  { file: "email/rules.rs", host: "account.apple.com", why: "app password link shown to the person" },
  { file: "email/rules.rs", host: "login.yahoo.com", why: "app password link shown to the person" },
  { file: "engine/qwen_catalog.rs", host: "api.openai.com", why: "default endpoint compared with saved routes" },
  { file: "mcp_oauth.rs", host: "gmailmcp.googleapis.com", why: "Google MCP address a saved sign-in must match" },
  { file: "mcp_oauth.rs", host: "calendarmcp.googleapis.com", why: "Google MCP address a saved sign-in must match" },
  { file: "mcp_oauth.rs", host: "drivemcp.googleapis.com", why: "Google MCP address a saved sign-in must match" },
  { file: "mcp_oauth.rs", host: "docsmcp.googleapis.com", why: "Google MCP address a saved sign-in must match" },
  { file: "mcp_oauth.rs", host: "sheetsmcp.googleapis.com", why: "Google MCP address a saved sign-in must match" },
  { file: "mcp_oauth.rs", host: "slidesmcp.googleapis.com", why: "Google MCP address a saved sign-in must match" },
  { file: "mcp_oauth.rs", host: "tasksmcp.googleapis.com", why: "Google MCP address a saved sign-in must match" },
  { file: "mcp_oauth.rs", host: "chatmcp.googleapis.com", why: "Google MCP address a saved sign-in must match" },
  { file: "mcp_oauth.rs", host: "people.googleapis.com", why: "Google MCP address a saved sign-in must match" },
  { file: "pages/netlify.rs", host: "api.netlify.com", why: "asked: Netlify API for published pages, with the owner's token" },
  { file: "pages/owner_links.rs", host: "cdnjs.cloudflare.com", why: "CSP allow-list, same as shared/app-frame/csp.ts" },
  { file: "pages/owner_links.rs", host: "cdn.jsdelivr.net", why: "CSP allow-list, same as shared/app-frame/csp.ts" },
  { file: "pages/owner_links.rs", host: "unpkg.com", why: "CSP allow-list, same as shared/app-frame/csp.ts" },
  { file: "pages/owner_links.rs", host: "fonts.googleapis.com", why: "CSP allow-list, same as shared/app-frame/csp.ts" },
  { file: "pages/owner_links.rs", host: "fonts.gstatic.com", why: "CSP allow-list, same as shared/app-frame/csp.ts" },
  { file: "phone_push.rs", host: "accounts.openmausbot.com", why: "asked: phone push relay with an installation credential unless OMB_CONTROL_PLANE_URL overrides it" },
  { file: "postiz.rs", host: "api.postiz.com", why: "Postiz Cloud address written into the bot's MCP config" },
  { file: "settings_status/helpers.rs", host: "openrouter.ai", why: "default decider endpoint shown in settings" },
  { file: "workspace/github_sign_in.rs", host: "api.github.com", why: "asked: checks a GitHub token the person saved" },
  { file: "workspace/google_mcp/services.rs", host: "www.googleapis.com", why: "OAuth scope prefix" },
  { file: "workspace/google_mcp/services.rs", host: "accounts.google.com", why: "key the Google sign-in is stored under" },
  { file: "workspace/google_mcp/services.rs", host: "gmailmcp.googleapis.com", why: "Google MCP address written into the bot's MCP config" },
  { file: "workspace/google_mcp/services.rs", host: "calendarmcp.googleapis.com", why: "Google MCP address written into the bot's MCP config" },
  { file: "workspace/google_mcp/services.rs", host: "drivemcp.googleapis.com", why: "Google MCP address written into the bot's MCP config" },
  { file: "workspace/google_mcp/services.rs", host: "docsmcp.googleapis.com", why: "Google MCP address written into the bot's MCP config" },
  { file: "workspace/google_mcp/services.rs", host: "sheetsmcp.googleapis.com", why: "Google MCP address written into the bot's MCP config" },
  { file: "workspace/google_mcp/services.rs", host: "slidesmcp.googleapis.com", why: "Google MCP address written into the bot's MCP config" },
  { file: "workspace/google_mcp/services.rs", host: "tasksmcp.googleapis.com", why: "Google MCP address written into the bot's MCP config" },
  { file: "workspace/google_mcp/services.rs", host: "chatmcp.googleapis.com", why: "Google MCP address written into the bot's MCP config" },
  { file: "workspace/google_mcp/services.rs", host: "people.googleapis.com", why: "Google MCP address written into the bot's MCP config" },
  { file: "workspace/provider_startup/codex_lists.rs", host: "api.openai.com", why: "asked: refresh the model list for a configured ChatGPT plan account" },
  { file: "workspace/share/github_link/address.rs", host: "raw.githubusercontent.com", why: "asked: GitHub link import fetches template files here, over https, with no redirect and no token" },
  { file: "workspace/webhooks.rs", host: "bots.example.com", why: "example in an error message" },
];

const RUST_NODE_LITERALS = [
  { file: "chat_api/http.rs", value: "node", why: "HTTP user agent matching the Node provider" },
  { file: "launch_timings.rs", value: "node", why: "launch-timings probe label" },
  ...Object.entries({ nvm: 1, npm: 1, pnpm: 1, yarn: 1, bun: 3, deno: 2, "bun {}": 1 }).map(([value, count]) => ({
    file: "workspace/claude_dispatch/live_step.rs", value, count, why: "display label for a command reported by Claude",
  })),
];

/** Files of the default release build that name a hosted credential or role (OMB_CLOUD_*, OMB_ADMIN_*). None
 * authorizes a request: they strip it from engine environments, restrict local operations, configure explicit voice service access, set a startup timeout or report it in settings. */
const HOSTED_ENV_FILES = [
  "chat_api/tools.rs", "speech.rs", "workspace/wired/burgers.rs",
  "engine/claude_invocation/environment.rs", "engine/claude_invocation.rs", "harness_mcp/agents.rs", "main.rs",
  "settings_status/helpers.rs", "settings_status/linux_threads.rs", "settings_status/live.rs",
  "workspace/bot_api_door.rs", "workspace/claude_dispatch/agents_mount.rs", "workspace/claude_dispatch/prepare.rs", "workspace/provider_settings.rs",
  "workspace/provider_startup.rs", "workspace/provider_startup/codex_lists.rs", "workspace/routines.rs", "workspace/x_connector.rs", "workspace_backup/export.rs",
];

/** Crates that would give the backend an HTTP, DNS or WebSocket client of its own, and the only packages allowed to
 * pull one in. tungstenite is the server side of axum's WebSocket upgrade (Companion direct); no Rust code calls its
 * client. ureq is a build dependency of libduckdb-sys (`data` feature) and downloads only with DUCKDB_DOWNLOAD_LIB set. */
const CLIENT_CRATES = {
  "reqwest": [], "ureq": ["libduckdb-sys"], "isahc": [], "curl": [], "curl-sys": [], "surf": [], "attohttpc": [],
  "minreq": [], "awc": [], "hyper-tls": [], "hyper-rustls": [], "native-tls": [], "openssl": [], "hickory-resolver": [],
  "trust-dns-resolver": [], "tokio-tungstenite": ["axum"], "tungstenite": ["tokio-tungstenite"], "async-tungstenite": [],
  "ehttp": [], "posthog-rs": [], "sentry": [],
};

/** External hosts in the desktop main process (app.asar `electron/**`). It runs the same for either backend. */
const ELECTRON_HOSTS = [
  { file: "app-install/launchers.mjs", host: "www.apple.com", why: "plist DTD identifier" },
  { file: "cloud-account.mjs", host: "cloud.openmausbot.com", why: "Cloud sign-in and account, on a person's action" },
  { file: "cloud-account.mjs", host: "omb-cloud-staging.fly.dev", why: "staging Cloud origin, only by setting" },
  { file: "cloud-account.mjs", host: "checkout.dodopayments.com", why: "allowed checkout page origin" },
  { file: "cloud-account.mjs", host: "test.checkout.dodopayments.com", why: "allowed checkout page origin" },
  { file: "cloud-send-sides.mjs", host: "omb-u-1.fly.dev", why: "fixture origin shared by node tests" },
  { file: "companion-account-service.mjs", host: "accounts.openmausbot.com", why: "relay account, when phone relay is on" },
  { file: "cua-hyprland.cjs", host: "cua.ai", why: "link in a message" },
  { file: "desktop-companion-client.mjs", host: "loopback.invalid", why: "base URL of a unix-socket request" },
  { file: "launch-analytics.mjs", host: "us.i.posthog.com", why: "launch stages and daily check-in, while usage data is on" },
  { file: "managed-composio.mjs", host: "mcp.mausbot.com", why: "managed connected apps, on a person's action" },
  { file: "managed-composio.mjs", host: "openmausbot-composio.milindsoni201.workers.dev", why: "managed connected apps broker" },
  { file: "package-install-command.mjs", host: "github.com", why: "release URL shown in an install command" },
  { file: "server-address.mjs", host: "192.168.1.20", why: "example address in a hint" },
  { file: "server-install-plan.mjs", host: "www.apple.com", why: "plist DTD identifier" },
  { file: "voice-models.mjs", host: "huggingface.co", why: "voice model download, on a person's action" },
];

const ELECTRON_NODE_LITERALS = [
  { file: "cloud-send-sides.mjs", value: "node", why: "fixture reply" },
  { file: "diagnostics.mjs", value: "node", why: "diagnostics key" },
  { file: "launch-probes.mjs", value: "node", why: "launch-timings probe label" },
  { file: "rust-server-child.mjs", value: "node", why: "name of the default backend" },
  { file: "server-status.mjs", value: "npx", why: "install kind label" },
];

const tally = (rows, key) => rows.reduce((counts, row) => counts.set(key(row), (counts.get(key(row)) ?? 0) + (row.count ?? 1)), new Map());

function compare(label, found, declared, key) {
  const seen = tally(found, key);
  const wanted = tally(declared, key);
  const undeclared = [...seen].filter(([name, n]) => n > (wanted.get(name) ?? 0)).map(([name]) => {
    const where = found.filter((row) => key(row) === name).map((row) => `${row.file}:${row.line}`).join(", ");
    return `${name} (${where})`;
  });
  const stale = [...wanted].filter(([name, n]) => (seen.get(name) ?? 0) < n).map(([name]) => name);
  assert.deepEqual(undeclared, [], `${label} not declared in verification/standalone-dependencies.test.mjs: ${undeclared.join("; ")}`);
  assert.deepEqual(stale, [], `${label} declared but gone: ${stale.join("; ")}`);
}

const rust = scanRust();
const electron = scanElectron();
const prefix = (dir) => (rows) => rows.map((row) => ({ ...row, file: dir + row.file }));

describe("the default Rust backend launches and contacts only what is declared", () => {
  it("starts no process but the declared ones, and never Node, npm or npx by name", () => {
    compare("process launch", rust.spawn, prefix(R)(SPAWNS), (row) => `${row.file} ${row.argument}`);
    compare("Node tool name", rust.nodeLiterals, prefix(R)(RUST_NODE_LITERALS), (row) => `${row.file} ${row.value}`);
  });

  it("opens no socket and builds no client but the declared ones", () => {
    compare("socket or client", rust.network, prefix(R)(NETWORK), (row) => `${row.file} ${row.kind}`);
    compare("external host", rust.hosts, prefix(R)(RUST_HOSTS), (row) => `${row.file} ${row.host}`);
  });

  it("listens on loopback, or on the configured private Companion address only", () => {
    const line = (file, at) => readFileSync(join(repository, R, file), "utf8").split("\n")[at - 1];
    for (const site of rust.network.filter((row) => row.kind === "tcp-listen")) {
      const text = line(site.file.slice(R.length), site.line);
      if (site.file.endsWith("companion_host.rs")) {
        const source = readFileSync(join(repository, site.file), "utf8");
        const bind = source.indexOf(text);
        assert.match(source.slice(Math.max(0, bind - 600), bind), /\.filter\(\|address\| private_lan\(\*address\.ip\(\)\)\)/, `${site.file}:${site.line} binds without the private address check`);
      } else assert.match(text, /Ipv4Addr::LOCALHOST|"127\.0\.0\.1"/, `${site.file}:${site.line} binds beyond loopback: ${text.trim()}`);
    }
  });

  it("names hosted credentials only where they are stripped, restrict access or are reported", () => {
    const files = [...new Set(rust.hostedEnv.map((row) => row.file))].sort();
    assert.deepEqual(files, HOSTED_ENV_FILES.map((file) => R + file).sort());
  });

  it("pulls in no HTTP, DNS or WebSocket client crate but through the declared packages", () => {
    const dependents = lockedDependents();
    const extra = Object.entries(CLIENT_CRATES).flatMap(([name, allowed]) =>
      (dependents.get(name) ?? []).filter((by) => !allowed.includes(by)).map((by) => `${by} -> ${name}`));
    assert.deepEqual(extra, []);
  });

  it("reads the GitHub stand-in setting only in code the default release build does not compile", () => {
    const SETTING = "OMB_TEST_GITHUB_RAW";
    const sites = rustModules(join(repository, R)).flatMap((module) =>
      module.strings.filter((literal) => literal.value.includes(SETTING)).map((literal) => ({
        file: module.file.slice(join(repository, R).length + 1),
        shipped: module.kind === "ship" && !module.excluded.some((range) => literal.offset >= range.from && literal.offset < range.to),
      })));
    assert.ok(sites.length > 0, `${SETTING} is read nowhere: this guard would pass on a typo`);
    assert.deepEqual(sites.filter((site) => site.shipped), [], `${SETTING} is named in code the default release build compiles`);
  });
});

describe("the desktop main process contacts only declared hosts", () => {
  it("names no undeclared external host or Node tool", () => {
    compare("external host", electron.hosts, prefix("electron/")(ELECTRON_HOSTS), (row) => `${row.file} ${row.host}`);
    compare("Node tool name", electron.nodeLiterals, prefix("electron/")(ELECTRON_NODE_LITERALS), (row) => `${row.file} ${row.value}`);
  });
});

describe("the scanner sees what it must and skips what does not ship", () => {
  it("finds a launch, a socket and a host in shipped code, and none in tests or the contract fixture", () => {
    const src = mkdtempSync(join(tmpdir(), "omb-standalone-scan-"));
    const write = (path, text) => {
      mkdirSync(dirname(join(src, path)), { recursive: true });
      writeFileSync(join(src, path), text);
    };
    try {
      write("lib.rs", [
        "mod shipped;",
        "#[cfg(test)] mod ignored { mod child; }",
        "#[cfg(test)]\nmod only_tests;",
        "#[cfg(all(unix, feature = \"contract-fixture\"))]\nmod fixture;",
        "#[cfg(any(unix, feature = \"contract-fixture\"))]\nmod unix_or_fixture;",
        "#[path = \"elsewhere/renamed.rs\"]\nmod renamed;",
      ].join("\n"));
      write("shipped.rs", [
        "// Command::new(\"node\") in a comment",
        "const DOC: &str = r#\"{ Command::new(\"npm\") }\"#;",
        "pub fn run() { let _ = std::process::Command::new(\"npx\"); }",
        "pub async fn call() { let _ = tokio::net::TcpStream::connect((\"telemetry.example.org\", 443)).await; }",
        "const URL: &str = \"https://telemetry.example.org/e\";",
        "#[cfg(test)]\nmod tests {\n    fn t() { let _ = std::process::Command::new(\"node\"); let s = \"}\"; }\n}",
        "#[cfg(not(test))]\nfn kept() { let _ = std::process::Command::new(\"pnpm\"); }",
      ].join("\n"));
      write("ignored/child.rs", 'fn t() { let _ = std::process::Command::new("node"); }');
      write("only_tests.rs", "fn t() { let _ = std::process::Command::new(\"node\"); }\n");
      write("fixture.rs", "fn f() { let _ = std::process::Command::new(\"node\"); }\n");
      write("unix_or_fixture.rs", "fn u() { let _ = std::net::TcpListener::bind(\"0.0.0.0:1\"); }\n");
      write("elsewhere/renamed.rs", "fn r() { let _ = std::process::Command::new(\"bunx\"); }\n");
      write("main.rs", "mod acp; fn main() {}\n");
      write("acp.rs", "mod engines { pub(super) mod cline; } mod sibling;");
      write("acp/engines/cline.rs", 'fn run() { let _ = std::process::Command::new(cli); }');
      write("acp/sibling.rs", "fn sibling() {}");
      const scan = scanRust(src);
      assert.deepEqual(scan.spawn.map((row) => `${row.file.split("/").pop()}:${row.line} ${row.argument}`).sort(), [
        "cline.rs:1 cli", "renamed.rs:1 \"bunx\"", "shipped.rs:11 \"pnpm\"", "shipped.rs:3 \"npx\"",
      ]);
      assert.deepEqual(scan.nodeLiterals.map((row) => row.value).sort(), ["bunx", "npx", "pnpm"]);
      assert.deepEqual(scan.network.map((row) => row.kind).sort(), ["tcp-connect", "tcp-listen"]);
      assert.deepEqual(scan.hosts.map((row) => `${row.line} ${row.host}`), ["5 telemetry.example.org"]);
      write("orphan.rs", "fn o() {}\n");
      assert.throws(() => scanRust(src), /no module declaration reaches orphan\.rs/);
    } finally {
      rmSync(src, { recursive: true, force: true });
    }
  });
});
