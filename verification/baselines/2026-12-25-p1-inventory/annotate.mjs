import { readFileSync, writeFileSync, readdirSync, statSync } from "node:fs";
import { join, relative } from "node:path";
const repo = process.argv[2];
const file = join(repo, "verification/upstream-features.json");
const features = JSON.parse(readFileSync(file, "utf8"));
const { result } = JSON.parse(readFileSync(process.argv[3], "utf8"));
const S = "backend/rust/src/";
const modules = {
  "desktop-bootstrap": ["desktop.rs", "workspace_lease.rs"],
  "workspace-access": ["standalone_sessions.rs", "devices.rs", "workspace/read_grant.rs"],
  "workspace-storage": ["workspace/projection.rs", "registry.rs"],
  "bot-registry": ["workspace/bot_lifecycle.rs", "workspace/bot_profile.rs", "workspace/first_bot.rs"],
  "chat-turns": ["workspace/claude_dispatch.rs", "workspace/claude_turn.rs", "stop_line.rs"],
  "conversation-branch": ["workspace/history.rs"],
  "conversation-edit-and-retry": ["workspace/edit_request.rs"],
  "bot-api": ["workspace/bot_api.rs"],
  "tasks-and-threads": ["workspace/task_writes.rs", "workspace/writable.rs", "thread_link.rs"],
  "live-events": ["events.rs", "write_deadline.rs", "workspace/snapshot_cache.rs"],
  "mobile-direct": ["companion.rs", "companion_host.rs"],
  "engine-adapters": ["engine.rs", "codex.rs", "workspace/provider_startup.rs", "workspace/engine_fill.rs"],
  "model-catalog-feeds": ["engine/startup_catalog.rs"],
  "skills-and-tools": ["skills.rs", "workspace/wired.rs"],
  "community-packages": ["botmrr.rs", "community_catalog.rs", "workspace/share.rs"],
  "workspace-backup": ["workspace_backup.rs", "workspace/backup_routes.rs"],
  "routines": ["routines.rs", "workspace/routines.rs"],
  "credentials-and-sandbox": ["engine/seatbelt.rs", "settings_credentials.rs", "template_privacy.rs"],
  "connected-apps": ["workspace/shell_reads.rs"],
  "mobile-standalone-pairing": ["standalone_sessions.rs"],
  "webhooks": ["webhooks.rs", "workspace/webhooks.rs"],
  "notifications": ["workspace/inbox.rs"],
  "cache-administration": ["caches.rs", "workspace/admin_routes.rs"],
  "performance-diagnostics": ["perf_diagnostics.rs", "launch_timings.rs", "workspace/diagnostics.rs"],
  "announcements": ["announcements.rs"],
  "workspace-appearance": ["themes.rs", "brand.rs", "workspace/themes.rs"],
  "conversation-assets-and-search": ["workspace/attachments.rs"],
  "agent-memory": ["memory.rs"],
  "workspace-configuration": ["settings_status.rs", "workspace/provider_settings.rs", "workspace/config_audience.rs"],
  "rooms-teams-and-delegation": ["workspace/harness_handoffs.rs"],
  "compute-placement-and-moves": ["bot_link.rs", "cloud_send.rs", "bot_move_files.rs"],
  "usage-accounting": ["usage.rs", "workspace/usage.rs", "workspace/limit_resets.rs"],
  "internal-agent-contracts": ["harness_mcp.rs", "claude_hook.rs"],
  "mobile-data-boundary": ["companion.rs"],
  "data-workspace": ["data.rs"],
  "skill-burgers": ["skill_burger.rs"],
  "sentinel": ["sentinel.rs"],
};
const commands = { "cli-and-packaging": ["sentinel", "sqlite-version"], "internal-agent-contracts": ["claude-hook", "mcp"] };
const hosts = {
  "automatic-service-requests": ["raw.githubusercontent.com", "us.i.posthog.com"],
  "connected-apps": ["docs.composio.dev", "dashboard.composio.dev", "logos.composio.dev", "backend.composio.dev", "openmausbot-composio.milindsoni201.workers.dev", "mcp.mausbot.com", "docs.openmausbot.com", "connect.composio.dev"],
  "hosted-sign-in-and-cloud": ["omb-cloud-staging.fly.dev", "cloud.openmausbot.com", "accounts.openmausbot.com", "test.checkout.dodopayments.com", "checkout.dodopayments.com", "omb-u-1.fly.dev", "admin.openmausbot.com"],
  "mobile-hosted-delivery": ["relay1.openmausbot.com"],
  "chat-and-local-apps": ["mausbot.com"],
  "compute-placement-and-moves": ["www.openmausbot.com"],
};
const lines = [];
(function walk(d) { for (const e of readdirSync(d)) { const p = join(d, e); if (statSync(p).isDirectory()) { if (e !== "tests") walk(p); continue; }
  if (!e.endsWith(".rs") || e === "tests.rs" || e === "properties.rs") continue;
  const src = readFileSync(p, "utf8").split("\n"); const keep = [];
  for (let i = 0; i < src.length; i++) { if (src[i] === "#[cfg(test)]" && /^mod \w+ \{/.test(src[i + 1] ?? "")) break; keep.push(src[i]); }
  lines.push({ path: relative(repo, p), text: keep.join("\n") }); } })(join(repo, S));
lines.sort((a, b) => a.path.localeCompare(b.path));
function home(r) {
  const q = `"${r}"`;
  const all = lines.filter((l) => l.text.includes(q));
  return (all.find((l) => l.text.includes(`.route(${q}`) || l.text.includes(`.route(\n            ${q}`)) ?? all[0])?.path;
}
for (const f of features) {
  const row = result.find((r) => r.id === f.id);
  const routes = [...new Set(row.routes.filter((x) => !x.generic && x.rust && !x.matchedOn).map((x) => x.route))].sort()
    .map((r) => ({ path: r, file: home(r) })).filter((r) => r.file);
  const rust = {};
  if (routes.length) rust.routes = routes;
  if (commands[f.id]) rust.commands = commands[f.id];
  if (modules[f.id]) rust.modules = modules[f.id].map((m) => S + m);
  if (Object.keys(rust).length) f.rust = rust; else delete f.rust;
  if (hosts[f.id]) { f.contracts ??= {}; f.contracts.networkHosts = hosts[f.id]; }
}
writeFileSync(file, JSON.stringify(features, null, 2) + "\n");
console.log(features.filter((f) => f.rust).map((f) => `${f.id}: ${f.rust.routes?.length ?? 0} routes, ${f.rust.modules?.length ?? 0} modules, ${f.rust.commands?.length ?? 0} commands`).join("\n"));
