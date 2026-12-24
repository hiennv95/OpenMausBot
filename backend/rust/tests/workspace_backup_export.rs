#![cfg(unix)]

#[path = "../src/test_upstream.rs"]
mod test_upstream;

use omb_backend::workspace_backup::{BackupError, ExportOptions, create};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::Command;

const PASSWORD: &str = "correct horse battery";

fn node(script: &str, args: &[&str]) -> String {
    let output = Command::new("node")
        .args(["--input-type=module", "-e", script])
        .args(args)
        .current_dir(test_upstream::root())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

/// Pinned Node's own export of a data folder.
const NODE_EXPORTS: &str = r#"
import { createWorkspaceBackupSnapshot } from './server/workspace-backup.ts';
const made = await createWorkspaceBackupSnapshot(process.argv[1], { password: process.argv[2], appVersion: '0.1.213' });
process.stdout.write(made.path);
"#;

/// Pinned Node's own staging of a backup (decrypt, tar checks, manifest, checksums, roster and database counts),
/// then what it staged.
const NODE_STAGES: &str = r#"
import { readdirSync, readFileSync, lstatSync } from 'node:fs';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { stageWorkspaceBackup } from './server/workspace-backup.ts';
const [backup, password, into] = process.argv.slice(1);
const staged = await stageWorkspaceBackup(into, backup, { password, currentAppVersion: '9.9.9' });
const dir = join(into, '.backups', staged.id, 'staged');
const manifest = JSON.parse(readFileSync(join(dir, 'manifest.json'), 'utf8'));
const files = {};
const walk = (d, p = '') => { for (const n of readdirSync(d).sort()) { const f = join(d, n), rel = p ? p + '/' + n : n; if (lstatSync(f).isDirectory()) walk(f, rel); else if (!/\.db$/.test(n)) files[rel] = readFileSync(f, 'utf8'); } };
walk(join(dir, 'data'));
const db = new DatabaseSync(join(dir, 'data', 'messages.db'), { readOnly: true });
const rows = db.prepare('SELECT * FROM messages ORDER BY id').all();
const mode = db.prepare('PRAGMA journal_mode').get();
process.stdout.write(JSON.stringify({ manifest, files, rows, mode }));
"#;

fn fixture(root: &Path) -> Connection {
    let write = |path: &str, text: &str| {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    };
    write(
        "config.json",
        r#"{"profile":{"name":"Ada"},"language":"en","computerName":"sk-secret-name","features":{"skillAuthoring":true},"threadTitles":{"followUp":true}}"#,
    );
    write(
        "bots.json",
        r#"[{"id":"bot-1","name":"One","threadId":"t1","tasks":[{"threadId":"t2"}]}]"#,
    );
    write("groups.json", "[]");
    write(
        "webhooks.json",
        r#"{"webhooks":[{"id":"w","secretHash":"h","sealedSecret":"s","name":"n"}],"deleted":[{"webhook":{"id":"d","sealedSecret":"s"}}]}"#,
    );
    write("attachments/a.txt", "hello");
    write("bots/bot-1/SOUL.md", "soul");
    write(
        &format!(
            "workspaces/bot-1/{}/deep.txt",
            "d".repeat(60) + "/" + &"e".repeat(60)
        ),
        "long",
    );
    write("workspaces/bot-1/node_modules/x/index.js", "dep");
    write("workspaces/bot-1/src/__pycache__/m.pyc", "x");
    write("workspaces/bot-1/chrome/Local State", "{}");
    write("workspaces/bot-1/chrome/Default/Cookies", "cookie");
    write("sessions.json", "{}");
    write("providers/codex/auth.json", "secret");
    write("logins-key", "secret");
    write("environment-id", "id");
    write("tools/bin", "tool");
    write("bot-link.json", "{}");
    fs::write(root.join("run.sh"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(root.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    let db = Connection::open(root.join("messages.db")).unwrap();
    db.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))
        .unwrap();
    db.execute_batch(
        "CREATE TABLE messages (id INTEGER PRIMARY KEY, thread_id TEXT, body TEXT);
         CREATE TABLE thread_state (thread_id TEXT PRIMARY KEY);
         INSERT INTO messages (thread_id, body) VALUES ('t1', 'first'), ('t1', 'second'), ('t2', 'third');
         INSERT INTO thread_state VALUES ('t1'), ('t2');",
    )
    .unwrap();
    assert!(
        root.join("messages.db-wal").metadata().unwrap().len() > 0,
        "the rows must still be in the log"
    );
    db
}

fn rust_export(root: &Path) -> std::path::PathBuf {
    let options = ExportOptions {
        password: PASSWORD,
        app_version: "0.1.213",
        client_state: Default::default(),
    };
    create(root, &options).unwrap().path
}

fn staged(backup: &Path) -> Value {
    let into = tempfile::tempdir().unwrap();
    serde_json::from_str(&node(
        NODE_STAGES,
        &[
            backup.to_str().unwrap(),
            PASSWORD,
            into.path().to_str().unwrap(),
        ],
    ))
    .unwrap()
}

fn comparable(mut staged: Value) -> Value {
    let summary = staged["manifest"]["summary"].as_object_mut().unwrap();
    for key in ["id", "createdAt"] {
        summary.remove(key);
    }
    staged["manifest"]
        .as_object_mut()
        .unwrap()
        .remove("sourceDataDir");
    for entry in staged["manifest"]["entries"].as_array_mut().unwrap() {
        if entry["path"].as_str().unwrap().ends_with(".db") {
            let size = entry.as_object_mut().unwrap();
            size.remove("size");
            size.remove("sha256");
        }
    }
    staged["manifest"]["summary"]
        .as_object_mut()
        .unwrap()
        .remove("bytes");
    staged
}

#[test]
fn pinned_node_restores_a_rust_export_and_lists_what_its_own_export_lists() {
    let work = tempfile::tempdir().unwrap();
    let (for_node, for_rust) = (work.path().join("a"), work.path().join("b"));
    for dir in [&for_node, &for_rust] {
        fs::create_dir(dir).unwrap();
    }
    let _live_a = fixture(&for_node);
    let _live_b = fixture(&for_rust);
    let from_node = node(NODE_EXPORTS, &[for_node.to_str().unwrap(), PASSWORD]);
    let from_rust = rust_export(&for_rust);
    let (node_view, rust_view) = (staged(Path::new(&from_node)), staged(&from_rust));
    assert_eq!(
        rust_view["rows"].as_array().unwrap().len(),
        3,
        "rows held only in the log reached the snapshot"
    );
    assert_eq!(rust_view["mode"], json!({"journal_mode": "delete"}));
    let paths: Vec<_> = rust_view["manifest"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap().to_owned())
        .collect();
    for left_out in [
        "sessions.json",
        "providers",
        "logins-key",
        "environment-id",
        "tools",
        "bot-link.json",
        "messages.db-wal",
        "workspaces/bot-1/node_modules",
        "workspaces/bot-1/src/__pycache__",
        "workspaces/bot-1/chrome",
    ] {
        assert!(
            !paths
                .iter()
                .any(|p| p == left_out || p.starts_with(&format!("{left_out}/"))),
            "{left_out} was carried"
        );
    }
    assert!(
        !rust_view["files"]["config.json"]
            .as_str()
            .unwrap()
            .contains("sk-secret")
    );
    assert!(
        !rust_view["files"]["webhooks.json"]
            .as_str()
            .unwrap()
            .contains("secretHash")
    );
    assert_eq!(comparable(rust_view), comparable(node_view));
}

#[test]
fn a_format_3_workspace_is_exported_with_its_threads_taken_from_the_rows() {
    let work = tempfile::tempdir().unwrap();
    let (for_node, for_rust) = (work.path().join("a"), work.path().join("b"));
    for dir in [&for_node, &for_rust] {
        fs::create_dir(dir).unwrap();
    }
    let lives: Vec<_> = [&for_node, &for_rust]
        .into_iter()
        .map(|dir| {
            let live = fixture(dir);
            fs::write(dir.join("bots.json"), r#"[{"id":"bot-1","name":"One"}]"#).unwrap();
            fs::write(dir.join("data-format.json"), r#"{"format":3}"#).unwrap();
            let registry = Connection::open(dir.join("registry.db")).unwrap();
            registry
                .execute_batch(
                    "CREATE TABLE threads (owner_kind TEXT, owner_id TEXT, seq INTEGER, record TEXT);
                     INSERT INTO threads VALUES ('bot', 'bot-1', 0, '{\"threadId\":\"t1\"}'), ('bot', 'bot-1', 1, '{\"threadId\":\"t2\"}');
                     PRAGMA user_version = 3;",
                )
                .unwrap();
            live
        })
        .collect();
    let from_node = node(NODE_EXPORTS, &[for_node.to_str().unwrap(), PASSWORD]);
    let from_rust = rust_export(&for_rust);
    let (node_view, rust_view) = (staged(Path::new(&from_node)), staged(&from_rust));
    let bots: Value =
        serde_json::from_str(rust_view["files"]["bots.json"].as_str().unwrap()).unwrap();
    assert_eq!(bots[0]["tasks"].as_array().unwrap().len(), 2);
    assert_eq!(comparable(rust_view), comparable(node_view));
    drop(lives);
}

fn tree(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    fn walk(base: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        names.sort();
        for path in names {
            let rel = path
                .strip_prefix(base)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            if rel == ".backups" || rel.contains("-wal") || rel.contains("-shm") {
                continue;
            }
            if path.is_dir() && !path.is_symlink() {
                out.push((rel, Vec::new()));
                walk(base, &path, out);
            } else {
                out.push((rel, fs::read(&path).unwrap_or_default()));
            }
        }
    }
    walk(root, root, &mut out);
    out
}

#[test]
fn what_a_rust_export_cannot_carry_is_refused_and_leaves_the_workspace_alone() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("w");
    fs::create_dir(&root).unwrap();
    let _live = fixture(&root);
    let before = tree(&root);
    let options = ExportOptions {
        password: PASSWORD,
        app_version: "0.1.213",
        client_state: Default::default(),
    };
    let leaves = |root: &Path| {
        fs::read_dir(root.join(".backups"))
            .map(|d| d.count())
            .unwrap_or(0)
    };

    symlink("attachments/a.txt", root.join("link")).unwrap();
    assert!(matches!(
        create(&root, &options),
        Err(BackupError::Refused(_))
    ));
    fs::remove_file(root.join("link")).unwrap();

    fs::write(root.join("Webhooks-Events.json"), "{}").unwrap();
    assert!(matches!(
        create(&root, &options),
        Err(BackupError::Refused(_))
    ));
    fs::remove_file(root.join("Webhooks-Events.json")).unwrap();

    fs::write(root.join("bad:name"), "x").unwrap();
    assert!(matches!(
        create(&root, &options),
        Err(BackupError::Refused(_))
    ));
    fs::remove_file(root.join("bad:name")).unwrap();

    fs::write(root.join("bots.json"), r#"[{"id":"a b"}]"#).unwrap();
    assert!(matches!(
        create(&root, &options),
        Err(BackupError::Refused(_))
    ));
    fs::write(
        root.join("bots.json"),
        &before.iter().find(|(p, _)| p == "bots.json").unwrap().1,
    )
    .unwrap();

    let short = ExportOptions {
        password: "short",
        ..ExportOptions {
            password: "",
            app_version: "x",
            client_state: Default::default(),
        }
    };
    assert!(matches!(
        create(&root, &short),
        Err(BackupError::BadPassword)
    ));

    assert_eq!(leaves(&root), 0, "a refused export leaves no job folder");
    assert_eq!(tree(&root), before);
}

/// Pinned Node's export of a folder, then its staging: the `config.json` the archive holds, or the error Node gave.
const NODE_OUTCOME: &str = r#"
import { readdirSync, readFileSync, mkdtempSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createWorkspaceBackupSnapshot, stageWorkspaceBackup } from './server/workspace-backup.ts';
const [dir, password, names] = process.argv.slice(1);
try {
  const made = await createWorkspaceBackupSnapshot(dir, { password });
  const into = mkdtempSync(join(tmpdir(), 'omb-stage-'));
  const staged = await stageWorkspaceBackup(into, made.path, { password, currentAppVersion: '9.9.9' });
  const manifest = JSON.parse(readFileSync(join(into, '.backups', staged.id, 'staged', 'manifest.json'), 'utf8'));
  const config = (() => { try { return readFileSync(join(into, '.backups', staged.id, 'staged', 'data', 'config.json'), 'utf8'); } catch { return null; } })();
  process.stdout.write(JSON.stringify({ ok: true, paths: manifest.entries.map((e) => e.path), config }));
} catch (error) {
  process.stdout.write(JSON.stringify({ ok: false, error: String(error.message).slice(0, 200) }));
}
"#;

fn rust_outcome(root: &Path) -> Value {
    let options = ExportOptions {
        password: PASSWORD,
        app_version: "0.1.213",
        client_state: Default::default(),
    };
    match create(root, &options) {
        Err(error) => json!({"ok": false, "error": error.to_string()}),
        Ok(made) => {
            let into = tempfile::tempdir().unwrap();
            let staged = staged_in(&made.path, into.path());
            let paths: Vec<_> = staged["manifest"]["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["path"].clone())
                .collect();
            json!({"ok": true, "paths": paths, "config": staged["files"].get("config.json").cloned().unwrap_or(Value::Null)})
        }
    }
}

fn staged_in(backup: &Path, into: &Path) -> Value {
    let script = NODE_STAGES.replace(
        "const db = new DatabaseSync(join(dir, 'data', 'messages.db'), { readOnly: true });\nconst rows = db.prepare('SELECT * FROM messages ORDER BY id').all();\nconst mode = db.prepare('PRAGMA journal_mode').get();",
        "const rows = [], mode = null;",
    );
    serde_json::from_str(&node(
        &script,
        &[backup.to_str().unwrap(), PASSWORD, into.to_str().unwrap()],
    ))
    .unwrap()
}

fn outcomes(files: &[(&str, &str)]) -> (Value, Value) {
    let work = tempfile::tempdir().unwrap();
    let (a, b) = (work.path().join("a"), work.path().join("b"));
    for dir in [&a, &b] {
        for (name, text) in files {
            let file = dir.join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
    }
    let from_node: Value =
        serde_json::from_str(&node(NODE_OUTCOME, &[a.to_str().unwrap(), PASSWORD, ""])).unwrap();
    (from_node, rust_outcome(&b))
}

#[test]
fn a_config_in_the_schemas_own_form_is_carried_exactly_as_node_carries_it() {
    for config in [
        r#"{"profile":{"name":"Ada","email":"a@b.c","aboutMe":"hi","avatarUrl":""},"language":"vi","features":{"skillAuthoring":false,"browser":true,"shareLearnedSkills":"ask","skillReviewSteps":10,"pointAndAsk":true},"threadTitles":{"followUp":true}}"#,
        r#"{"profile":{"name":" padded "},"computerName":"Mac","features":{}}"#,
        r#"{"threadTitles":{"followUp":false,"model":null}}"#,
        "{}",
    ] {
        let (node, rust) = outcomes(&[("config.json", config)]);
        assert_eq!(node["ok"], true, "{config}");
        assert_eq!(rust, node, "{config}");
    }
}

#[test]
fn a_config_not_in_normal_form_is_refused_where_node_would_change_or_reject_it() {
    let secret_in_profile = r#"{"profile":{"name":"Ada","apiKey":"sk-live-123"}}"#;
    let secret_in_features = r#"{"features":{"browser":true,"token":"sk-live-123"}}"#;
    let (node, rust) = outcomes(&[("config.json", secret_in_profile)]);
    assert!(
        node["config"]
            .as_str()
            .is_some_and(|c| !c.contains("sk-live")),
        "Node drops an unknown nested field"
    );
    assert_eq!(rust["ok"], false);
    let (node, rust) = outcomes(&[("config.json", secret_in_features)]);
    assert!(
        node["config"]
            .as_str()
            .is_some_and(|c| !c.contains("sk-live"))
    );
    assert_eq!(rust["ok"], false);
    for invalid in [
        r#"{"language":5}"#,
        r#"{"features":{"browser":"yes"}}"#,
        r#"{"profile":{"name":3}}"#,
        r#"{"threadTitles":{"followUp":"x"}}"#,
        "[]",
    ] {
        let (node, rust) = outcomes(&[("config.json", invalid)]);
        assert_eq!(node["ok"], false, "{invalid}");
        assert_eq!(rust["ok"], false, "{invalid}");
    }
}

#[test]
fn every_spelling_forbidden_archive_path_decides_is_decided_as_node_decides_it() {
    // The exemptions are a legacy mailbox file, the thread rows and the bot-link state.
    let mut seen = [0, 0];
    for name in [
        "Email.json.enc",
        "EMAIL-KEY",
        "Email-Key.1.ab-c.tmp",
        "Registry.db",
        "REGISTRY.GENERATION",
        "Registry-Backups/x",
        "Bots.before-rows.json",
        "Registry.db.damaged-1",
        "Bot-Link.json",
        "BOT-LINK-FILES/f",
        "Bot-Link-Ended.json",
        "Sessions.json",
        "Tools/x",
        "Providers/x",
        "Logins-Key",
        "Hook-Tokens/a",
        "Environment-Id",
        "Platform-V1/x",
        "Config.json.bak.20261222-101010",
        "Webhooks.json",
        "plain.txt",
    ] {
        let (node, rust) = outcomes(&[(name, "x")]);
        assert_eq!(rust["ok"], node["ok"], "{name}: Node {node}, Rust {rust}");
        seen[usize::from(node["ok"] == true)] += 1;
        if node["ok"] == true {
            assert_eq!(rust["paths"], node["paths"], "{name}");
        }
    }
    assert!(
        seen[0] >= 6 && seen[1] >= 8,
        "the list must hold both refusals and carried spellings: {seen:?}"
    );
}

/// Pinned Node's export and staging of many configs in one process: for each, the `config.json` it archived, or why it refused.
const NODE_CONFIGS: &str = r#"
import { mkdtempSync, mkdirSync, writeFileSync, readFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createWorkspaceBackupSnapshot, stageWorkspaceBackup } from './server/workspace-backup.ts';
const [password, ...configs] = process.argv.slice(1);
const out = [];
for (const text of configs) {
  const dir = mkdtempSync(join(tmpdir(), 'omb-cfg-'));
  writeFileSync(join(dir, 'config.json'), text);
  try {
    const made = await createWorkspaceBackupSnapshot(dir, { password });
    const into = mkdtempSync(join(tmpdir(), 'omb-cfg-stage-'));
    const staged = await stageWorkspaceBackup(into, made.path, { password, currentAppVersion: '9.9.9' });
    out.push({ ok: true, config: readFileSync(join(into, '.backups', staged.id, 'staged', 'data', 'config.json'), 'utf8') });
  } catch (error) { out.push({ ok: false, error: String(error.message).slice(0, 160) }); }
}
process.stdout.write(JSON.stringify(out));
"#;

const STAGE_CONFIGS: &str = r#"
import { mkdtempSync, readFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { stageWorkspaceBackup } from './server/workspace-backup.ts';
const [password, ...backups] = process.argv.slice(1);
const out = [];
for (const backup of backups) {
  const into = mkdtempSync(join(tmpdir(), 'omb-cfg-stage-'));
  try {
    const staged = await stageWorkspaceBackup(into, backup, { password, currentAppVersion: '9.9.9' });
    out.push({ ok: true, config: readFileSync(join(into, '.backups', staged.id, 'staged', 'data', 'config.json'), 'utf8') });
  } catch (error) { out.push({ ok: false, error: String(error.message).slice(0, 160) }); }
}
process.stdout.write(JSON.stringify(out));
"#;

fn compare_configs(configs: &[String]) -> Vec<(Value, Value)> {
    let mut args = vec![PASSWORD];
    args.extend(configs.iter().map(String::as_str));
    let from_node: Vec<Value> = serde_json::from_str(&node(NODE_CONFIGS, &args)).unwrap();
    let work = tempfile::tempdir().unwrap();
    let mut made = Vec::new();
    for (index, config) in configs.iter().enumerate() {
        let dir = work.path().join(index.to_string());
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("config.json"), config).unwrap();
        let options = ExportOptions {
            password: PASSWORD,
            app_version: "0.1.213",
            client_state: Default::default(),
        };
        made.push(
            create(&dir, &options)
                .map(|m| m.path.to_string_lossy().into_owned())
                .map_err(|e| e.to_string()),
        );
    }
    let paths: Vec<&str> = made.iter().filter_map(|m| m.as_deref().ok()).collect();
    let mut args = vec![PASSWORD];
    args.extend(paths);
    let mut staged = serde_json::from_str::<Vec<Value>>(&node(STAGE_CONFIGS, &args))
        .unwrap()
        .into_iter();
    let from_rust = made.into_iter().map(|m| match m {
        Ok(_) => staged.next().unwrap(),
        Err(error) => json!({"ok": false, "refused": true, "error": error}),
    });
    from_node.into_iter().zip(from_rust).collect()
}

const VALID_CONFIGS: &[&str] = &[
    r#"{"budgets":{"monthlyUsd":0,"warnAtPercent":1}}"#,
    r#"{"budgets":{"warnAtPercent":100,"monthlyUsd":1000000}}"#,
    r#"{"budgets":{"monthlyUsd":12.5}}"#,
    r#"{"budgets":{}}"#,
    r#"{"billing":{"currency":"USD","prices":{"openai/gpt-5":{"inputPerMillion":1.5,"outputPerMillion":0},"default":{"outputPerMillion":2,"inputPerMillion":1,"cachedInputPerMillion":0.25}}}}"#,
    r#"{"billing":{"prices":{}}}"#,
    r#"{"rooms":{"turnTimeoutMinutes":1}}"#,
    r#"{"rooms":{"turnTimeoutMinutes":1440}}"#,
    r#"{"threads":{"maxConcurrentPerBot":16}}"#,
    r#"{"threads":{"eventLogRetentionDays":3650,"eventLogMaxBytes":262144,"maxConcurrentPerBot":1}}"#,
    r#"{"threads":{"maxConcurrentPerBot":2,"eventLogMaxBytes":4294967296}}"#,
    r#"{"localVm":{"mode":"pool","maxInstances":8,"idleTimeoutMinutes":5,"preserveInstalledApps":false,"memoryGb":128,"cpus":64}}"#,
    r#"{"localVm":{"cpus":1,"memoryGb":2,"mode":"per-bot"}}"#,
    r#"{"browserProfiles":[]}"#,
    r#"{"threadTitles":{"followUp":true,"model":{"instanceId":"codex","model":"gpt-5"}}}"#,
    r#"{"threadTitles":{"model":null}}"#,
    r#"{"language":"vi","profile":{"avatarUrl":"","name":"x","aboutMe":"y"},"rooms":{"turnTimeoutMinutes":30},"budgets":{"monthlyUsd":5}}"#,
];

const INVALID_CONFIGS: &[&str] = &[
    r#"{"budgets":{"monthlyUsd":-1}}"#,
    r#"{"budgets":{"monthlyUsd":1000001}}"#,
    r#"{"budgets":{"monthlyUsd":"5"}}"#,
    r#"{"budgets":{"warnAtPercent":0}}"#,
    r#"{"budgets":{"warnAtPercent":101}}"#,
    r#"{"budgets":{"warnAtPercent":1.5}}"#,
    r#"{"billing":{"currency":"usd"}}"#,
    r#"{"billing":{"currency":"USDX"}}"#,
    r#"{"billing":{"prices":{"m":{"inputPerMillion":-1,"outputPerMillion":0}}}}"#,
    r#"{"billing":{"prices":{"m":{"inputPerMillion":1}}}}"#,
    r#"{"billing":{"prices":{"":{"inputPerMillion":1,"outputPerMillion":1}}}}"#,
    r#"{"rooms":{"turnTimeoutMinutes":0}}"#,
    r#"{"rooms":{"turnTimeoutMinutes":1441}}"#,
    r#"{"rooms":{}}"#,
    r#"{"threads":{"maxConcurrentPerBot":0}}"#,
    r#"{"threads":{"maxConcurrentPerBot":17}}"#,
    r#"{"threads":{}}"#,
    r#"{"threads":{"maxConcurrentPerBot":1,"eventLogMaxBytes":262143}}"#,
    r#"{"threads":{"maxConcurrentPerBot":1,"eventLogMaxBytes":4294967297}}"#,
    r#"{"threads":{"maxConcurrentPerBot":1,"eventLogRetentionDays":0}}"#,
    r#"{"threads":{"maxConcurrentPerBot":1,"extra":true}}"#,
    r#"{"localVm":{"mode":"x"}}"#,
    r#"{"localVm":{"maxInstances":0}}"#,
    r#"{"localVm":{"maxInstances":9}}"#,
    r#"{"localVm":{"idleTimeoutMinutes":4}}"#,
    r#"{"localVm":{"idleTimeoutMinutes":1441}}"#,
    r#"{"localVm":{"memoryGb":1}}"#,
    r#"{"localVm":{"memoryGb":129}}"#,
    r#"{"localVm":{"cpus":0}}"#,
    r#"{"localVm":{"cpus":65}}"#,
    r#"{"localVm":{"memoryGb":4.5}}"#,
    r#"{"threadTitles":{"model":{"instanceId":"codex","model":"gpt-5","extra":1}}}"#,
    r#"{"threadTitles":{"model":{"instanceId":"codex","model":"has space"}}}"#,
    r#"{"threadTitles":{"model":{"instanceId":"","model":"m"}}}"#,
    r#"{"features":{"skillReviewSteps":2}}"#,
    r#"{"features":{"skillReviewSteps":101}}"#,
    r#"{"features":{"shareLearnedSkills":"maybe"}}"#,
    r#"{"profile":{"aboutMe":"x","avatarUrl":5}}"#,
];

/// Node changes or accepts these (it drops unknown nested fields, trims, migrates); Rust must not carry them as they are.
const NOT_IN_FORM: &[&str] = &[
    r#"{"budgets":{"monthlyUsd":5,"apiKey":"sk-live-1"}}"#,
    r#"{"billing":{"prices":{"123":{"inputPerMillion":1,"outputPerMillion":1}}}}"#,
    r#"{"billing":{"prices":{"m":{"inputPerMillion":1,"outputPerMillion":1,"token":"sk-live-1"}}}}"#,
    r#"{"localVm":{"mode":"shared","password":"sk-live-1"}}"#,
    r#"{"browserProfiles":[{"id":"p","name":"P"}]}"#,
    r#"{"threadTitles":{"model":{"instanceId":" codex ","model":"gpt-5"}}}"#,
    r#"{"budgets":{"monthlyUsd":1e3}}"#,
    r#"{"budgets":{"monthlyUsd":10.0}}"#,
];

#[test]
fn every_config_section_is_carried_as_node_carries_it_or_refused() {
    let configs: Vec<String> = VALID_CONFIGS
        .iter()
        .chain(INVALID_CONFIGS)
        .chain(NOT_IN_FORM)
        .map(|c| (*c).to_owned())
        .collect();
    let results = compare_configs(&configs);
    for (index, (node, rust)) in results.iter().enumerate() {
        let config = &configs[index];
        if index < VALID_CONFIGS.len() {
            assert_eq!(node["ok"], true, "Node refused {config}: {node}");
            assert_eq!(rust, node, "{config}");
        } else if index < VALID_CONFIGS.len() + INVALID_CONFIGS.len() {
            assert_eq!(node["ok"], false, "Node accepted {config}: {node}");
            assert_eq!(
                rust["refused"], true,
                "Rust did not refuse {config}: {rust}"
            );
        } else {
            assert_eq!(
                rust["refused"], true,
                "Rust did not refuse {config}: {rust}"
            );
            if node["ok"] == true {
                let kept = node["config"].as_str().unwrap();
                assert!(
                    !kept.contains("sk-live"),
                    "Node kept the secret in {config}"
                );
            }
        }
    }
}
