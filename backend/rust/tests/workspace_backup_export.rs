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
