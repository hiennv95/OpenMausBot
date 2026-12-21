#![cfg(unix)]

#[path = "../src/test_upstream.rs"]
mod test_upstream;

use omb_backend::bot_move_files::{
    moved_file_path, omitted_from_workspace_backup, valid_relative, walks_into,
};
use std::process::Command;

const ORACLE: &str = r#"
import { movedFilePath, walksInto } from './server/cloud-send-files.ts';
import { omittedFromWorkspaceBackup } from './server/workspace-backup.ts';
import { validRelative } from './server/workspace-backup-paths.ts';
const paths = JSON.parse(process.argv[1]);
process.stdout.write(JSON.stringify(paths.map((p) => [omittedFromWorkspaceBackup(p), validRelative(p), movedFilePath(p), walksInto(p)])));
"#;

const TOPS: &[&str] = &[
    ".backups",
    "tools",
    "browser",
    "cache",
    "tmp",
    "environment-id",
    "sessions.json",
    "sessions.json.open",
    "sessions.json.3.ab-12.tmp",
    "bot-link.json",
    "BOT-LINK.json",
    "bot-link-files",
    "registry.db",
    "Registry.db",
    "registry.db.aside-1",
    "bots.json.unaccepted-2",
    "groups.json.placing-x",
    "registry.generation",
    "waits.json",
    "data-format.json",
    "openmausbot-server.lease.9",
    "box-create-requests.lock.1",
    "perm-ab_C-1.sock",
    "perm-.sock",
    "perm-a b.sock",
    "platform-v1",
    "PLATFORM-V1",
    "automation-queues.db-wal",
    "automation-queues.db.key",
    "command-allowlist.json",
    "command-allowlist.json.1.abc.tmp",
    "mcp-oauth.json",
    "mcp-oauth.json.unparsed-3",
    "mcp-oauth.sealed.unreadable-1",
    "boat-sign-in.json",
    "remote-teammates.json",
    "logins.json.enc",
    "logins-key",
    "webhook-key",
    "grok-connector-key",
    "email.json.enc",
    "Email-Key",
    "email-key.2.ab.tmp",
    "icloud-calendar-key",
    "Telegram.json.enc",
    "connected-apps-installation.json",
    "team-policy.json",
    "people-connections",
    "github",
    "github-x",
    "config.json",
    "config.json.bak.20261222-101010",
    "config.json.bak.20261222-101010-2",
    "config.json.unreadable-0123456789ab",
    "config.json.4.tmp",
    "config.json.4.ab-c.tmp",
    "webhooks.json.1.tmp",
    "providers",
    "providersx",
    "caddy",
    "chrome-profile",
    ".agent-browser",
    "workspace-credentials.json",
    "external-runtimes.json",
    "browser-engine-key",
    "tunnel-account.json.2.tmp",
    "hook-tokens",
    "org-library",
    ".openmausbot-secrets",
    "bots",
    "workspaces",
    "task-workspaces",
    "vm-homes",
    "vm-home",
];

const BELOW: &[&str] = &[
    "",
    "/a.txt",
    "/x",
    "/catalog.json",
    "/catalog.json.0123abcd-0123-4567-89ab-0123456789ab.tmp",
    "/blobs/1",
    "/b1/data-tmp/q",
    "/b1/data-tmp",
    "/b1/data.duckdb",
    "/.openmausbot-secrets/k",
    "/0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef.folders.json",
    "/0123456789ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef.cleanup-pending.1.a.tmp",
    "/h/.browser-profiles/p",
    "/.browser-profiles",
];

const BOT_PATHS: &[&str] = &[
    "workspaces/bot-1/notes.md",
    "workspaces/bot-1/MEMORY.md",
    "workspaces/bot-1/memory",
    "workspaces/bot-1/memory/a.md",
    "workspaces/bot-1/skills/s/SKILL.md",
    "workspaces/bot-1/.claude/x",
    "workspaces/bot-1/.agents",
    "workspaces/bot-1/.grokx/y",
    "workspaces/bot-1/node_modules/p/i.js",
    "workspaces/bot-1/a/node_modules",
    "workspaces/bot-1/con",
    "workspaces/bot-1/CON.txt",
    "workspaces/bot-1/com0",
    "workspaces/bot-1/lpt9.md",
    "workspaces/bot-1/a.",
    "workspaces/bot-1/a ",
    "workspaces/bot-1/a:b",
    "workspaces/bot-1/a\\b",
    "workspaces/bot-1/./a",
    "workspaces/bot-1/../a",
    "workspaces/bot-1//a",
    "workspaces/bot 1/a",
    "workspaces/bot-1",
    "workspaces/bot-1/",
    "workspaces/bøt/a",
    "task-workspaces/bot-1/thread-2/out.txt",
    "task-workspaces/bot-1/thread-2/.claude/skills/s",
    "task-workspaces/bot-1/out.txt",
    "task-workspaces/bot-1/thread-2",
    "workspaces/bot-1/.openmausbot-secrets/key",
    "/workspaces/bot-1/a",
    "workspaces/bot-1/é.md",
];

#[test]
fn bot_move_paths_match_pinned_node() {
    let mut paths: Vec<String> = BOT_PATHS.iter().map(|path| (*path).to_owned()).collect();
    for top in TOPS {
        for below in BELOW {
            paths.push(format!("{top}{below}"));
        }
    }
    let output = Command::new("node")
        .args(["--input-type=module", "-e", ORACLE])
        .arg(serde_json::to_string(&paths).unwrap())
        .current_dir(test_upstream::root())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let expected: Vec<[bool; 4]> = serde_json::from_slice(&output.stdout).unwrap();
    let mismatches: Vec<_> = paths
        .iter()
        .zip(expected)
        .filter_map(|(path, node)| {
            let rust = [
                omitted_from_workspace_backup(path),
                valid_relative(path),
                moved_file_path(path),
                walks_into(path),
            ];
            (rust != node).then(|| format!("{path:?}: Rust {rust:?}, Node {node:?}"))
        })
        .collect();
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}
