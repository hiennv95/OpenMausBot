#![cfg(unix)]
//! Slice 1 of F2: applying a staged restore, differentially against pinned Node's own `commitPendingWorkspaceRestore`
//! and `startPendingWorkspaceRestore`, and a kill -9 at every step of either one finished or rolled back by the other.

#[path = "../src/test_upstream.rs"]
mod test_upstream;

use omb_backend::workspace_backup::{ApplyOptions, commit_pending, stage, start_pending};
use rusqlite::{Connection, types::ValueRef};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

static MILLISECONDS: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"\b1[6-9]\d{11}\b").unwrap());

const PASSWORD: &str = "correct horse battery";

fn node_in(
    script: &str,
    args: &[&str],
    env: &[(&str, &str)],
    imports: &[&Path],
) -> std::process::Output {
    let mut command = Command::new("node");
    for import in imports {
        command.arg("--import").arg(import);
    }
    command
        .args(["--input-type=module", "-e", script])
        .args(args)
        .envs(env.iter().copied())
        .current_dir(test_upstream::root())
        .output()
        .unwrap()
}

fn node(script: &str, args: &[&str]) -> String {
    let output = node_in(script, args, &[], &[]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

/// The databases of a workspace, made with Node's own schema (server/message-db.ts, runtime/store.ts).
const NODE_DATABASES: &str = r#"
import { DatabaseSync } from 'node:sqlite';
import { join } from 'node:path';
import { ensureSearchIndex } from './server/cjk-search.ts';
import { openRuntimeStore } from './server/runtime/store.ts';
const [dir, root] = process.argv.slice(1);
const db = new DatabaseSync(join(dir, 'messages.db'));
db.exec(`PRAGMA journal_mode = WAL;
  CREATE TABLE messages (thread_id TEXT NOT NULL, id TEXT NOT NULL, at INTEGER NOT NULL, role TEXT NOT NULL, kind TEXT NOT NULL, text TEXT, json TEXT NOT NULL, PRIMARY KEY (thread_id, id));
  CREATE TABLE thread_state (thread_id TEXT PRIMARY KEY, active_leaf_id TEXT);
  CREATE TABLE chat_followups (id TEXT PRIMARY KEY, kind TEXT NOT NULL, owner_id TEXT NOT NULL, thread_id TEXT NOT NULL, send_id TEXT, status TEXT NOT NULL, payload TEXT NOT NULL);`);
ensureSearchIndex(db, { table: 'messages', fts: 'messages_fts', view: 'messages_search', triggerPrefix: 'messages_fts' });
const rows = [
  ['t1', 'm1', 1, 'user', 'text', `Look at ${root}/notes.md and ${root}/sub/x.txt, not ${root}-other or ${root}x.\n\n<attached-image path="${root}/attachments/a.png" name="a.png" />\n\n\`\`\`\n<attached-image path="${root}/attachments/a.png" />\n\`\`\``, { attachments: [{ kind: 'image', path: `${root}/attachments/a.png` }], cwd: `${root}/ignored-key-not-path` }],
  ['t1', 'm2', 2, 'bot', 'text', '日本語のテキストandEnglish混在 ' + root, { file: { path: `${root}/attachments/a.png` }, card: { localPath: `${root}/x/../y` } }],
  ['t2', 'm3', 3, 'user', 'text', 'plain', {}],
];
for (const [thread, id, at, role, kind, text, extra] of rows) {
  const message = { id, role, kind, at, text, ...extra };
  db.prepare('INSERT INTO messages (thread_id, id, at, role, kind, text, json) VALUES (?, ?, ?, ?, ?, ?, ?)').run(thread, id, at, role, kind, text, JSON.stringify(message));
}
db.prepare('INSERT INTO thread_state VALUES (?, ?)').run('t1', 'm2');
db.prepare('INSERT INTO thread_state VALUES (?, ?)').run('t2', 'm3');
for (const status of ['pending', 'dispatching', 'interrupted', 'cancelled', 'sent']) {
  db.prepare("INSERT INTO chat_followups VALUES (?, 'bot', 'bot-1', 't1', ?, ?, ?)").run(status, 'send-' + status, status, JSON.stringify({ text: `Again ${root}/notes.md`, replyToId: 'm1', prompt: 'Source-only context', attachments: [{ path: `${root}/attachments/a.png` }] }));
}
db.close();
const base = { rootId: '', depth: 0, origin: { kind: 'person', source: 'chat', quote: 'Ship it' }, requester: { kind: 'person', threadId: 't1' },
  assignee: { botId: 'bot-1', destination: { kind: 'standing_thread', threadId: 't1' } }, mode: 'work', reply: 'resume', brief: 'Ship it', level: 'ask', levelSource: 'own',
  executions: 1, restarts: 0, createdAt: 1000, lastActivityAt: 2000, rework: false, version: 1 };
const runtime = openRuntimeStore(join(dir, 'runtime.db'));
runtime.insert({ ...base, id: 'done', rootId: 'done', status: 'completed', outcome: 'done', finishedAt: 2000, result: 'Built' }, { kind: 'enqueued', at: 1000 });
runtime.insert({ ...base, id: 'live', rootId: 'live', status: 'running', restart: 'rerun', result: '', createdAt: 3000, lastActivityAt: 3000, startedAt: 3000, question: undefined }, { kind: 'started', at: 3000 });
runtime.insert({ ...base, id: 'asking', rootId: 'asking', status: 'waiting', result: '', createdAt: 4000, lastActivityAt: 4000, question: { text: 'which?' }, answer: 'this' }, { kind: 'started', at: 4000 });
runtime.close();
"#;

const NODE_EXPORT: &str = r#"
import { createWorkspaceBackupSnapshot } from './server/workspace-backup.ts';
const made = await createWorkspaceBackupSnapshot(process.argv[1], { password: process.argv[2], appVersion: '0.1.213' });
process.stdout.write(made.path);
"#;

/// Pinned Node: stage, commit, and start as the server does; prints the result or the error text.
const NODE_RESTORE: &str = r#"
import { stageWorkspaceBackup, commitPendingWorkspaceRestore } from './server/workspace-backup.ts';
import { startPendingWorkspaceRestore } from './server/workspace-restore-attempts.ts';
const [dest, backup, password, mode] = process.argv.slice(1);
const out = {};
try {
  if (mode === 'full' || mode === 'commit') {
    const staged = await stageWorkspaceBackup(dest, backup, { password, currentAppVersion: '9.9.9' });
    out.id = staged.id;
    out.commit = commitPendingWorkspaceRestore(dest, staged.id);
  }
  if (mode !== 'commit') out.start = startPendingWorkspaceRestore(dest, { log: () => {} });
} catch (error) { out.error = error.message; }
process.stdout.write(JSON.stringify(out));
"#;

/// Counts the renames that finish a restore, and stops the process at the one named by OMB_F2_KILL_AT before it happens.
const NODE_KILLER: &str = r#"
import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
const at = Number(process.env.OMB_F2_KILL_AT), log = process.env.OMB_F2_STEPS_FILE;
let count = 0;
const original = fs.renameSync;
fs.renameSync = (from, to) => {
  count++;
  if (log) fs.appendFileSync(log, String(from).replace(/.*[/]/, '') + '\n');
  if (count === at) process.kill(process.pid, 'SIGKILL');
  return original(from, to);
};
syncBuiltinESMExports();
"#;

fn write(root: &Path, path: &str, text: &str) {
    let file = root.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

/// A workspace, in data format 2 or 3, whose paths all name `root`.
fn workspace(root: &Path, format: u8, owner: &str) {
    let r = root.to_str().unwrap();
    fs::create_dir_all(root).unwrap();
    write(
        root,
        "config.json",
        &format!(
            r#"{{"profile":{{"name":"{owner}"}},"language":"{}","features":{{"skillAuthoring":true,"sharedComputers":{}}}}}"#,
            if owner == "source" { "ja" } else { "en" },
            owner != "source"
        ),
    );
    write(
        root,
        "bots.json",
        &format!(
            r#"[{{"id":"bot-1","name":"One","threadId":"t1","cwd":"{r}/task-workspaces/bot-1/t1","soul":"Read {r}/notes.md and {r}/bots/bot-1/SOUL.md.","voice":"v","tasks":[{{"threadId":"t2","cwd":"/elsewhere/project","pinnedCwd":"{r}/x"}}]}}]"#
        ),
    );
    write(
        root,
        "groups.json",
        &format!(
            r#"[{{"id":"room","memberIds":["bot-1"],"cwd":"{r}/rooms/room","bulletin":"See {r}/b.md."}}]"#
        ),
    );
    write(
        root,
        "routines.json",
        &format!(
            r#"{{"version":1,"routines":[{{"id":"r1","enabled":true,"prompt":"Check {r}/notes.md","updatedAt":5}}],"runs":[{{"id":"q","status":"queued","target":"room-goal"}},{{"id":"w","status":"waiting"}},{{"id":"d","status":"completed"}}]}}"#
        ),
    );
    write(
        root,
        "webhooks.json",
        r#"{"version":1,"webhooks":[{"id":"hook","endpointId":"e","enabled":true,"name":"n"},{"id":"other","endpointId":"e2","enabled":true}],"deliveries":[{"id":"x"}],"deleted":[]}"#,
    );
    write(
        root,
        "calendar-calls.json",
        r#"{"version":1,"calls":[{"id":"c","nextRunAt":100}]}"#,
    );
    write(
        root,
        "app-triggers.json",
        r#"{"version":1,"triggers":[{"id":"t","enabled":true}],"attempts":[],"deleted":[]}"#,
    );
    write(root, "delegations.json", r#"{"thread":[{"id":"pending"}]}"#);
    write(root, "delegation-receipts.json", r#"[{"id":"receipt"}]"#);
    write(
        root,
        "messages-t9.json",
        &format!(
            r#"[{{"id":"j1","text":"see {r}/n.md","attachments":[{{"path":"{r}/attachments/a.png"}}]}}]"#
        ),
    );
    write(root, "attachments/a.png", "png-bytes");
    write(root, "notes.md", "notes");
    write(
        root,
        "bots/bot-1/SOUL.md",
        &format!("Remember {r}/notes.md, not {r}x, and {r}/attachments/a.png."),
    );
    write(
        root,
        "workspaces/bot-1/MEMORY.md",
        &format!("Memory of {r}/notes.md"),
    );
    write(root, "task-workspaces/bot-1/t1/work.txt", "work");
    write(
        root,
        "sessions.json",
        &format!(r#"{{"version":1,"sessions":[],"owner":"{owner}"}}"#),
    );
    write(
        root,
        "environment-id",
        if owner == "source" {
            "00000000-0000-4000-8000-000000000001"
        } else {
            "00000000-0000-4000-8000-000000000002"
        },
    );
    write(
        root,
        "waits.json",
        &format!(r#"{{"version":1,"waits":[{{"id":"{owner}-wait"}}]}}"#),
    );
    write(root, "logins-key", &format!("{owner}-secret"));
    write(root, "providers/codex/auth.json", &format!("{owner}-auth"));
    write(root, "tools/bin", "downloaded");
    write(root, "bot-link.json", &format!(r#"{{"owner":"{owner}"}}"#));
    write(
        root,
        "data-format.json",
        &format!(
            r#"{{"format":{format},"writtenBy":"0.1.213","writtenAt":"2026-12-01T00:00:00.000Z"}}"#
        ),
    );
    node(NODE_DATABASES, &[r, r]);
    if format == 3 {
        let registry = Connection::open(root.join("registry.db")).unwrap();
        registry
            .execute_batch(&format!(
                "CREATE TABLE threads (owner_kind TEXT, owner_id TEXT, seq INTEGER, record TEXT);
                 INSERT INTO threads VALUES ('bot', 'bot-1', 0, '{{\"threadId\":\"t2\",\"cwd\":\"/elsewhere/{owner}\"}}');
                 PRAGMA user_version = 3;"
            ))
            .unwrap();
    }
    if owner != "source" {
        write(
            root,
            "vm-home/.browser-profiles/Default/Cookies",
            "cookie-bytes",
        );
        write(root, "vm-home/other.txt", "other");
        symlink(
            "Default/Cookies",
            root.join("vm-home/.browser-profiles/link"),
        )
        .unwrap();
    }
}

fn export(source: &Path) -> PathBuf {
    node(NODE_EXPORT, &[source.to_str().unwrap(), PASSWORD]).into()
}

#[derive(Debug, PartialEq)]
enum Item {
    Dir(u32),
    File(u32, String),
}

fn dump(path: &Path) -> String {
    let db = Connection::open(path).unwrap();
    let mut tables: Vec<String> = db
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND name NOT LIKE '%_fts%' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    tables.sort();
    let mut out = String::new();
    for table in tables {
        out += &format!("# {table}\n");
        let mut statement = db
            .prepare(&format!("SELECT * FROM \"{table}\" ORDER BY 1, 2"))
            .unwrap();
        let width = statement.column_count();
        let mut rows = statement.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            let cells: Vec<String> = (0..width)
                .map(|i| match row.get_ref(i).unwrap() {
                    ValueRef::Null => "NULL".into(),
                    ValueRef::Integer(n) => n.to_string(),
                    ValueRef::Real(x) => x.to_string(),
                    ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned(),
                    ValueRef::Blob(b) => format!("{b:?}"),
                })
                .collect();
            out += &(cells.join(" | ") + "\n");
        }
    }
    let mode: String = db
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    out + &format!("journal_mode={mode}\n")
}

/// Times and random values the two servers cannot share; each is replaced by a mark, every other value is compared.
fn mask(value: &mut Value, kept_hash: &str) {
    match value {
        Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                if [
                    "createdAt",
                    "updatedAt",
                    "finishedAt",
                    "lastActivityAt",
                    "at",
                    "startedAt",
                ]
                .contains(&key.as_str())
                    && (item.is_number() || item.is_string())
                {
                    *item = json!("@time");
                } else if key == "secretHash" && item.as_str().is_some_and(|h| h != kept_hash) {
                    *item = json!("@random");
                } else {
                    mask(item, kept_hash);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|i| mask(i, kept_hash)),
        _ => {}
    }
}

/// Every file and folder under `root`, with its mode and its text (databases as their rows), the destination's own
/// path and the job's id replaced by marks. Job folders of staged backups are listed by name only.
fn tree(root: &Path, ids: &[&str]) -> BTreeMap<String, Item> {
    let mut out = BTreeMap::new();
    // A copy of a folder keeps the paths of the folder it was copied from: any sibling but the source is "the destination".
    let siblings = regex::Regex::new(&format!(
        "{}/([A-Za-z0-9_.-]+)",
        regex::escape(root.parent().unwrap().to_str().unwrap())
    ))
    .unwrap();
    let swap = |text: &str| {
        let mut text = siblings
            .replace_all(text, |c: &regex::Captures| {
                if &c[1] == "source" {
                    c[0].to_owned()
                } else {
                    "@dest".to_owned()
                }
            })
            .into_owned();
        for id in ids {
            text = text.replace(id, "@id");
        }
        text
    };
    fn walk(
        base: &Path,
        dir: &Path,
        out: &mut BTreeMap<String, Item>,
        swap: &dyn Fn(&str) -> String,
        job: bool,
    ) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = swap(&path.strip_prefix(base).unwrap().to_string_lossy());
            let meta = fs::symlink_metadata(&path).unwrap();
            let mode = meta.permissions().mode() & 0o777;
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if meta.file_type().is_symlink() {
                out.insert(
                    rel,
                    Item::File(0, format!("-> {}", fs::read_link(&path).unwrap().display())),
                );
            } else if meta.is_dir() {
                out.insert(rel.clone(), Item::Dir(mode));
                let inside_jobs =
                    dir.file_name().is_some_and(|n| n == ".backups") && name.len() == 36;
                if !inside_jobs && !job {
                    walk(base, &path, out, swap, false);
                }
            } else if name.contains("-wal")
                || name.contains("-shm")
                || name == "openmausbot-server.lease"
            {
            } else if name.ends_with(".db") {
                // Only the moment a restore ran is a time the two cannot share.
                out.insert(
                    rel,
                    Item::File(mode, swap(&MILLISECONDS.replace_all(&dump(&path), "@ms"))),
                );
            } else {
                out.insert(
                    rel,
                    Item::File(
                        mode,
                        swap(&String::from_utf8_lossy(&fs::read(&path).unwrap())),
                    ),
                );
            }
        }
    }
    walk(root, root, &mut out, &swap, false);
    out
}

fn masked_tree(root: &Path, ids: &[&str], kept: &str) -> BTreeMap<String, String> {
    tree(root, ids)
        .into_iter()
        .map(|(path, item)| {
            let text = match item {
                Item::Dir(mode) => format!("dir {mode:o}"),
                Item::File(mode, mut text) => {
                    if let Ok(mut value) = serde_json::from_str::<Value>(&text) {
                        mask(&mut value, kept);
                        text = serde_json::to_string(&value).unwrap();
                    }
                    format!("file {mode:o} {text}")
                }
            };
            (path, text)
        })
        .collect()
}

fn rust_restore(dest: &Path, backup: &Path) -> (String, Value) {
    let staged = stage(dest, backup, PASSWORD, Some("9.9.9")).unwrap();
    commit_pending(dest, &staged.id).unwrap();
    let result = start_pending(dest, &ApplyOptions::default(), &|_| {}).unwrap();
    (staged.id, result)
}

fn node_restore(dest: &Path, backup: &Path) -> (String, Value) {
    let out: Value = serde_json::from_str(&node(
        NODE_RESTORE,
        &[
            dest.to_str().unwrap(),
            backup.to_str().unwrap(),
            PASSWORD,
            "full",
        ],
    ))
    .unwrap();
    assert!(out.get("error").is_none(), "{out}");
    (out["id"].as_str().unwrap().to_owned(), out["start"].clone())
}

fn mask_result(mut result: Value, dest: &Path, id: &str) -> Value {
    mask(&mut result, "");
    serde_json::from_str(
        &result
            .to_string()
            .replace(dest.to_str().unwrap(), "@dest")
            .replace(id, "@id"),
    )
    .unwrap()
}

#[test]
fn a_restore_is_installed_as_pinned_node_installs_it_on_formats_2_and_3() {
    for (source_format, dest_format) in [(2, 2), (3, 3), (2, 3), (3, 2)] {
        let work = tempfile::tempdir().unwrap();
        let source = work.path().join("source");
        workspace(&source, source_format, "source");
        let backup = export(&source);
        let (for_node, for_rust) = (work.path().join("node"), work.path().join("rust"));
        for dest in [&for_node, &for_rust] {
            workspace(dest, dest_format, "dest");
            // Both destinations hold the same webhook secret to keep, written by the same hand.
            write(
                dest,
                "webhooks.json",
                &format!(
                    r#"{{"version":1,"webhooks":[{{"id":"hook","endpointId":"e","enabled":true,"secretHash":"{}","sealedSecret":"sealed-old"}}],"deleted":[]}}"#,
                    "a".repeat(64)
                ),
            );
        }
        let (node_id, node_result) = node_restore(&for_node, &backup);
        let (rust_id, rust_result) = rust_restore(&for_rust, &backup);
        assert_eq!(
            mask_result(rust_result, &for_rust, &rust_id),
            mask_result(node_result, &for_node, &node_id),
            "the result for formats {source_format} -> {dest_format}"
        );
        let hash = "a".repeat(64);
        let node_tree = masked_tree(&for_node, &[&node_id], &hash);
        let rust_tree = masked_tree(&for_rust, &[&rust_id], &hash);
        assert_eq!(
            rust_tree.keys().collect::<Vec<_>>(),
            node_tree.keys().collect::<Vec<_>>(),
            "the files of formats {source_format} -> {dest_format}"
        );
        for (path, text) in &node_tree {
            assert_eq!(
                &rust_tree[path], text,
                "{path} for formats {source_format} -> {dest_format}"
            );
        }
        // What was asked of the restore, besides being the same: the old workspace is whole in the safety copy.
        let safety = for_rust
            .join(".backups")
            .join(format!("safety-{rust_id}"))
            .join("data");
        assert_eq!(
            fs::read_to_string(safety.join("sessions.json")).ok(),
            None,
            "kept in place, not moved"
        );
        assert!(safety.join("waits.json").exists());
        assert_eq!(
            fs::read_to_string(for_rust.join("sessions.json")).unwrap(),
            r#"{"version":1,"sessions":[],"owner":"dest"}"#
        );
        assert!(
            fs::read_to_string(for_rust.join("bots.json"))
                .unwrap()
                .contains(&format!("{}/task-workspaces/bot-1/t1", for_rust.display()))
        );
    }
}

const SESSION_STATE: [&str; 11] = [
    "sessions.json.open",
    "hook-tokens/hook-a",
    "platform-v1/key",
    ".openmausbot-secrets/github",
    "bots/bot-1/.openmausbot-secrets/token",
    "command-allowlist.json",
    "automation-queues.db.key",
    "bot-link-ended.json",
    "bot-link-rooms.json",
    "bot-link-commands.json",
    "bot-link-files/f.bin",
];

/// Transcripts, receipts, configuration, rights, paired devices, pending work and automations after a restore, and what the
/// restore leaves behind of tokens, sessions and links: the same files, bytes and modes as pinned Node leaves.
#[test]
fn what_a_restore_keeps_drops_and_invalidates_is_what_pinned_node_does_on_formats_2_and_3() {
    for (source_format, dest_format) in [(2, 2), (3, 3), (2, 3), (3, 2)] {
        let work = tempfile::tempdir().unwrap();
        let source = work.path().join("source");
        let sides = [work.path().join("node"), work.path().join("rust")];
        for (root, owner) in [
            (&source, "source"),
            (&sides[0], "dest"),
            (&sides[1], "dest"),
        ] {
            workspace(
                root,
                if owner == "source" {
                    source_format
                } else {
                    dest_format
                },
                owner,
            );
            for name in SESSION_STATE {
                write(root, name, &format!("{owner}:{name}"));
            }
            write(
                root,
                "sessions.json",
                &format!(
                    r#"{{"version":1,"sessions":[{{"id":"{owner}-phone","scopes":["admin","client"],"tokenHash":"{owner}-hash"}}],"owner":"{owner}"}}"#
                ),
            );
        }
        let backup = export(&source);
        let (node_id, node_result) = node_restore(&sides[0], &backup);
        let (rust_id, rust_result) = rust_restore(&sides[1], &backup);
        assert_eq!(
            mask_result(rust_result, &sides[1], &rust_id),
            mask_result(node_result, &sides[0], &node_id),
            "the result for formats {source_format} -> {dest_format}"
        );
        let hash = "a".repeat(64);
        let node_tree = masked_tree(&sides[0], &[&node_id], &hash);
        let rust_tree = masked_tree(&sides[1], &[&rust_id], &hash);
        assert_eq!(
            rust_tree.keys().collect::<Vec<_>>(),
            node_tree.keys().collect::<Vec<_>>(),
            "the files for formats {source_format} -> {dest_format}"
        );
        for (path, text) in &node_tree {
            assert_eq!(
                &rust_tree[path], text,
                "{path} for formats {source_format} -> {dest_format}"
            );
        }
        for name in SESSION_STATE.iter().chain(&["sessions.json"]) {
            assert_eq!(
                fs::read_to_string(sides[1].join(name)).ok(),
                fs::read_to_string(sides[0].join(name)).ok(),
                "{name}"
            );
            let kept = fs::read_to_string(sides[1].join(name)).unwrap_or_default();
            assert!(
                !kept.contains("source"),
                "{name} carries the backup's {kept}"
            );
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Server {
    Rust,
    Node,
}

/// A child of this test binary: applies the restore of `dest` and stops itself with SIGKILL at the step named by the
/// environment. Run on its own it does nothing.
#[test]
fn child_that_applies_a_restore_and_dies() {
    let (Some(dest), Some(at)) = (
        std::env::var_os("OMB_F2_DEST"),
        std::env::var("OMB_F2_KILL_AT").ok(),
    ) else {
        return;
    };
    let at: usize = at.parse().unwrap();
    let log = std::env::var_os("OMB_F2_STEPS_FILE").map(PathBuf::from);
    let count = std::cell::Cell::new(0);
    let step = |name: &str| {
        if let Some(log) = &log {
            use std::io::Write;
            writeln!(
                fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(log)
                    .unwrap(),
                "{name}"
            )
            .unwrap();
        }
        count.set(count.get() + 1);
        if count.get() == at {
            rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::KILL)
                .unwrap();
        }
    };
    let options = ApplyOptions {
        step: &step,
        ..ApplyOptions::default()
    };
    let _ = start_pending(Path::new(&dest), &options, &|_| {});
}

/// Starts `dest` as `who` does and stops it before its `at`th step (0: never); true if it was stopped.
fn crash(who: Server, dest: &Path, at: usize, steps: &Path, killer: &Path) -> bool {
    let output = match who {
        Server::Rust => Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "child_that_applies_a_restore_and_dies",
                "--test-threads=1",
            ])
            .env("OMB_F2_DEST", dest)
            .env("OMB_F2_KILL_AT", at.to_string())
            .env("OMB_F2_STEPS_FILE", steps)
            .output()
            .unwrap(),
        Server::Node => node_in(
            NODE_RESTORE,
            &[dest.to_str().unwrap(), "-", PASSWORD, "recover"],
            &[
                ("OMB_F2_KILL_AT", &at.to_string()),
                ("OMB_F2_STEPS_FILE", steps.to_str().unwrap()),
            ],
            &[killer],
        ),
    };
    if at == 0 && !output.status.success() {
        eprintln!(
            "{who:?}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    !output.status.success()
}

fn recover(who: Server, dest: &Path) -> Value {
    match who {
        Server::Rust => start_pending(dest, &ApplyOptions::default(), &|_| {}).unwrap(),
        Server::Node => {
            let out: Value = serde_json::from_str(&node(
                NODE_RESTORE,
                &[dest.to_str().unwrap(), "-", PASSWORD, "recover"],
            ))
            .unwrap();
            assert!(out.get("error").is_none(), "{out}");
            out["start"].clone()
        }
    }
}

fn copy_dir(from: &Path, to: &Path) {
    assert!(
        Command::new("cp")
            .arg("-Rp")
            .arg(from)
            .arg(to)
            .status()
            .unwrap()
            .success()
    );
}

/// A destination whose restore is staged and committed by `who`, to be copied once for each crash.
fn committed(work: &Path, who: Server, backup: &Path, name: &str, format: u8) -> (PathBuf, String) {
    let dest = work.join(name);
    workspace(&dest, format, "dest");
    match who {
        Server::Rust => {
            let staged = stage(&dest, backup, PASSWORD, Some("9.9.9")).unwrap();
            commit_pending(&dest, &staged.id).unwrap();
            (dest, staged.id)
        }
        Server::Node => {
            let out: Value = serde_json::from_str(&node(
                NODE_RESTORE,
                &[
                    dest.to_str().unwrap(),
                    backup.to_str().unwrap(),
                    PASSWORD,
                    "commit",
                ],
            ))
            .unwrap();
            assert!(out.get("error").is_none(), "{out}");
            let id = out["id"].as_str().unwrap().to_owned();
            (dest, id)
        }
    }
}

fn data_tree(dest: &Path, id: &str) -> BTreeMap<String, String> {
    masked_tree(dest, &[id], &"a".repeat(64))
        .into_iter()
        .filter(|(path, _)| !path.starts_with(".backups"))
        .collect()
}

fn diff(a: &BTreeMap<String, String>, b: &BTreeMap<String, String>) -> Vec<String> {
    let mut out: Vec<String> = a
        .iter()
        .filter(|(k, v)| b.get(*k) != Some(v))
        .map(|(k, v)| format!("{k}: {v:.100}"))
        .collect();
    out.extend(
        b.keys()
            .filter(|k| !a.contains_key(*k))
            .map(|k| format!("missing {k}")),
    );
    out
}

#[test]
fn a_kill_at_every_step_leaves_the_old_workspace_or_the_new_one_whole_and_either_server_finishes_it()
 {
    let work = tempfile::tempdir().unwrap();
    let source = work.path().join("source");
    workspace(&source, 3, "source");
    let backup = export(&source);
    let killer = work.path().join("killer.mjs");
    fs::write(&killer, NODE_KILLER).unwrap();
    let mut report = Vec::new();
    for (crasher, recoverer) in [
        (Server::Rust, Server::Node),
        (Server::Rust, Server::Rust),
        (Server::Node, Server::Rust),
        (Server::Node, Server::Node),
    ] {
        // The whole restore and the untouched workspace, to compare what each crash leaves.
        let (template, id) = committed(
            work.path(),
            crasher,
            &backup,
            &format!("template-{crasher:?}-{recoverer:?}"),
            3,
        );
        let old = data_tree(&template, &id);
        let (whole, whole_id) = committed(
            work.path(),
            crasher,
            &backup,
            &format!("whole-{crasher:?}-{recoverer:?}"),
            3,
        );
        let finished = recover(recoverer, &whole);
        assert_eq!(finished["restored"], json!(true));
        let new = data_tree(&whole, &whole_id);
        assert_ne!(old, new);
        let steps = work.path().join(format!("steps-{crasher:?}.log"));
        let _ = fs::remove_file(&steps);
        let (probe, _) = committed(
            work.path(),
            crasher,
            &backup,
            &format!("probe-{crasher:?}-{recoverer:?}"),
            3,
        );
        assert!(
            !crash(crasher, &probe, 0, &steps, &killer),
            "a run of {crasher:?} that was never stopped was"
        );
        let names: Vec<String> = fs::read_to_string(&steps)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert!(names.len() > 10, "{names:?}");
        let (mut rolled_back, mut installed) = (0, 0);
        for at in 1..=names.len() {
            let dest = work
                .path()
                .join(format!("k-{crasher:?}-{recoverer:?}-{at}"));
            copy_dir(&template, &dest);
            let log = work.path().join(format!("k-{at}.log"));
            assert!(
                crash(crasher, &dest, at, &log, &killer),
                "step {at} ({}) of {crasher:?} did not stop it",
                names[at - 1]
            );
            recover(recoverer, &dest);
            let tree = data_tree(&dest, &id);
            if tree == new {
                installed += 1;
            } else if tree == old {
                rolled_back += 1;
            } else {
                panic!(
                    "{crasher:?} killed at step {at} ({}), {recoverer:?} recovered: neither the old workspace nor the new one: {:?} / {:?}",
                    names[at - 1],
                    diff(&tree, &new),
                    diff(&tree, &old)
                );
            }
            // Started again, the folder holds still: nothing is left to finish.
            let again = recover(recoverer, &dest);
            assert_eq!(again["restored"], json!(false), "{again}");
            assert_eq!(data_tree(&dest, &id), tree);
        }
        assert!(
            rolled_back > 0 && installed > 0,
            "{crasher:?}: {rolled_back} rolled back, {installed} finished"
        );
        report.push(format!("{crasher:?} stopped at each of {} steps, {recoverer:?} recovered: {rolled_back} rolled back whole, {installed} finished whole", names.len()));
    }
    eprintln!("{}", report.join("\n"));
}

/// What each damage does to a restore that is waiting for its start: the same on both servers, and never a change to the workspace.
#[test]
fn damage_after_a_restore_is_committed_changes_nothing_and_ends_as_it_does_on_pinned_node() {
    let work = tempfile::tempdir().unwrap();
    let source = work.path().join("source");
    workspace(&source, 2, "source");
    let backup = export(&source);
    let (template, id) = committed(work.path(), Server::Rust, &backup, "template", 2);
    let outside = work.path().join("outside");
    write(&outside, "sentinel.txt", "never touched");
    type Damage = fn(&Path, &str, &Path);
    let staged = |dest: &Path, id: &str| dest.join(".backups").join(id).join("staged").join("data");
    let cases: Vec<(&str, Damage)> = vec![
        ("a byte flipped in a staged file", |d, id, _| {
            let file = d.join(".backups").join(id).join("staged/data/notes.md");
            let mut bytes = fs::read(&file).unwrap();
            bytes[0] ^= 1;
            fs::write(file, bytes).unwrap();
        }),
        ("a staged file truncated", |d, id, _| {
            fs::write(
                d.join(".backups").join(id).join("staged/data/notes.md"),
                "no",
            )
            .unwrap()
        }),
        ("a staged file deleted", |d, id, _| {
            fs::remove_file(d.join(".backups").join(id).join("staged/data/notes.md")).unwrap()
        }),
        ("a file added to the staged data", |d, id, _| {
            fs::write(
                d.join(".backups").join(id).join("staged/data/extra.txt"),
                "x",
            )
            .unwrap()
        }),
        ("a staged file replaced by a link out", |d, id, o| {
            let file = d.join(".backups").join(id).join("staged/data/notes.md");
            fs::remove_file(&file).unwrap();
            symlink(o.join("sentinel.txt"), file).unwrap();
        }),
        ("the manifest's checksum changed", |d, id, _| {
            let file = d.join(".backups").join(id).join("staged/manifest.json");
            let text = fs::read_to_string(&file).unwrap();
            let at = text.find("\"sha256\":\"").unwrap() + 10;
            let mut bytes = text.into_bytes();
            bytes[at] = if bytes[at] == b'0' { b'1' } else { b'0' };
            fs::write(file, bytes).unwrap();
        }),
        ("a request naming no backup", |d, _, _| {
            fs::write(
                d.join(".backups/pending-restore.json"),
                r#"{"id":"00000000-0000-4000-8000-000000000000"}"#,
            )
            .unwrap()
        }),
        ("a request that is not an id", |d, _, _| {
            fs::write(
                d.join(".backups/pending-restore.json"),
                r#"{"id":"../../../outside"}"#,
            )
            .unwrap()
        }),
        ("the apply folder a link out", |d, id, o| {
            let apply = d.join(".backups").join(id).join("apply");
            let _ = fs::remove_dir_all(&apply);
            symlink(o, apply).unwrap();
        }),
        ("the safety copy a link out", |d, id, o| {
            symlink(o, d.join(".backups").join(format!("safety-{id}"))).unwrap()
        }),
        ("a journal that is not JSON", |d, _, _| {
            fs::write(d.join(".backups/restore-journal.json"), "{\"id\":").unwrap()
        }),
        ("a journal naming a path out", |d, id, _| {
            fs::write(
                d.join(".backups/restore-journal.json"),
                format!(
                    r#"{{"id":"{id}","phase":"applying","existing":["../outside"],"incoming":[]}}"#
                ),
            )
            .unwrap()
        }),
        ("a journal naming a nested path", |d, id, _| {
            fs::write(
                d.join(".backups/restore-journal.json"),
                format!(r#"{{"id":"{id}","phase":"applying","existing":["a/b"],"incoming":[]}}"#),
            )
            .unwrap()
        }),
        ("a journal naming the identity file", |d, id, _| {
            fs::write(d.join(".backups/restore-journal.json"), format!(r#"{{"id":"{id}","phase":"applying","existing":["environment-id"],"incoming":[]}}"#)).unwrap()
        }),
    ];
    let _ = staged;
    let mut differences = Vec::new();
    for (name, damage) in cases {
        let (for_node, for_rust) = (work.path().join("n"), work.path().join("r"));
        for dest in [&for_node, &for_rust] {
            let _ = fs::remove_dir_all(dest);
            copy_dir(&template, dest);
            damage(dest, &id, &outside);
        }
        let before = data_tree(&for_rust, &id);
        let node_out: Value = serde_json::from_str(&node(
            NODE_RESTORE,
            &[for_node.to_str().unwrap(), "-", PASSWORD, "recover"],
        ))
        .unwrap();
        let rust_out = start_pending(&for_rust, &ApplyOptions::default(), &|_| {});
        assert_eq!(
            fs::read_to_string(outside.join("sentinel.txt")).unwrap(),
            "never touched",
            "{name}"
        );
        // A link where the working folder goes is only replaced: the restore still installs, and writes nowhere else.
        if name == "the apply folder a link out" {
            assert_eq!(rust_out.unwrap()["restored"], json!(true));
            assert_eq!(node_out["start"]["restored"], json!(true));
            assert_eq!(
                data_tree(&for_rust, &id),
                data_tree(&for_node, &id).into_iter().collect(),
                "{name}"
            );
            assert_eq!(
                fs::read_dir(&outside).unwrap().count(),
                1,
                "{name}: a file appeared outside the folder"
            );
            continue;
        }
        assert_eq!(
            data_tree(&for_rust, &id),
            before,
            "{name}: the workspace changed"
        );
        assert_eq!(
            data_tree(&for_node, &id),
            before,
            "{name}: the workspace changed under Node"
        );
        assert_eq!(
            fs::read_dir(&outside).unwrap().count(),
            1,
            "{name}: a file appeared outside the folder"
        );
        let node_result = if node_out.get("error").is_some() {
            "error"
        } else if node_out["start"]["restored"] == json!(true) {
            "restored"
        } else {
            "not restored"
        };
        let rust_result = match &rust_out {
            Err(_) => "error",
            Ok(v) if v["restored"] == json!(true) => "restored",
            Ok(_) => "not restored",
        };
        assert_eq!(
            rust_result, node_result,
            "{name}: Node says {node_out}, Rust says {rust_out:?}"
        );
        assert_ne!(rust_result, "restored", "{name}");
        let (node_text, rust_text) = (
            node_out["error"].as_str().unwrap_or("").to_owned(),
            rust_out
                .as_ref()
                .err()
                .map(ToString::to_string)
                .unwrap_or_default(),
        );
        let receipt = |dest: &Path| {
            fs::read_to_string(dest.join(".backups/restore-set-aside.json"))
                .map(|t| serde_json::from_str::<Value>(&t).unwrap())
                .ok()
        };
        let (node_receipt, rust_receipt) = (receipt(&for_node), receipt(&for_rust));
        assert_eq!(
            rust_receipt
                .as_ref()
                .map(|r| (r["reason"].clone(), r["starts"].clone())),
            node_receipt
                .as_ref()
                .map(|r| (r["reason"].clone(), r["starts"].clone())),
            "{name}"
        );
        let words = |r: &Option<Value>| {
            r.as_ref()
                .and_then(|r| r["error"].as_str().map(str::to_owned))
                .unwrap_or_default()
        };
        if node_text != rust_text || words(&node_receipt) != words(&rust_receipt) {
            differences.push(format!(
                "{name}\n  Node:  {node_text} | {}\n  Rust:  {rust_text} | {}",
                words(&node_receipt),
                words(&rust_receipt)
            ));
        }
    }
    eprintln!(
        "{} damages ended as on Node; the words differ in:\n{}",
        14,
        differences.join("\n")
    );
}

/// A child of this test binary that commits the restore of `OMB_F2_COMMIT` (an id) in `OMB_F2_DEST`, and says how it ended.
#[test]
fn child_that_commits_a_restore() {
    let (Some(dest), Ok(id)) = (
        std::env::var_os("OMB_F2_DEST"),
        std::env::var("OMB_F2_COMMIT"),
    ) else {
        return;
    };
    let ended = match commit_pending(Path::new(&dest), &id) {
        Ok(_) => "committed".to_owned(),
        Err(error) => format!("refused: {error}"),
    };
    fs::write(std::env::var_os("OMB_F2_ENDED").unwrap(), ended).unwrap();
}

fn commit_in_child(dest: &Path, id: &str, work: &Path, limit_blocks: Option<u32>) -> String {
    let ended = work.join("ended.txt");
    let _ = fs::remove_file(&ended);
    let exe = std::env::current_exe().unwrap();
    // A shell ignores SIGXFSZ for its child and limits the size of any file the child writes, as a full disk does.
    let script = match limit_blocks {
        Some(blocks) => format!("trap '' XFSZ; ulimit -f {blocks}; exec \"$0\" \"$@\""),
        None => "exec \"$0\" \"$@\"".to_owned(),
    };
    let output = Command::new("sh")
        .args(["-c", &script])
        .arg(exe)
        .args([
            "--exact",
            "child_that_commits_a_restore",
            "--test-threads=1",
        ])
        .env("OMB_F2_DEST", dest)
        .env("OMB_F2_COMMIT", id)
        .env("OMB_F2_ENDED", &ended)
        .output()
        .unwrap();
    fs::read_to_string(&ended).unwrap_or_else(|_| format!("died: {}", output.status))
}

#[test]
fn a_restore_that_cannot_be_prepared_leaves_the_old_workspace_byte_for_byte() {
    let work = tempfile::tempdir().unwrap();
    let source = work.path().join("source");
    workspace(&source, 2, "source");
    write(&source, "attachments/big.bin", &"x".repeat(2 * 1024 * 1024));
    let backup = export(&source);
    let staged_in = |name: &str| {
        let dest = work.path().join(name);
        workspace(&dest, 2, "dest");
        let staged = stage(&dest, &backup, PASSWORD, Some("9.9.9")).unwrap();
        (dest, staged.id)
    };
    let untouched = |dest: &Path, id: &str, before: &BTreeMap<String, String>, what: &str| {
        assert_eq!(
            &data_tree(dest, id),
            before,
            "{what}: the workspace changed"
        );
        assert!(
            !dest.join(".backups/pending-restore.json").exists(),
            "{what}: a restore was requested"
        );
        assert!(
            !dest.join(".backups/restore-journal.json").exists(),
            "{what}: a journal was written"
        );
        assert!(
            !dest.join(".backups").join(format!("safety-{id}")).exists(),
            "{what}: a safety copy was made"
        );
    };

    // A disk with no room for the 2 MiB file.
    let (dest, id) = staged_in("full");
    let before = data_tree(&dest, &id);
    let ended = commit_in_child(&dest, &id, work.path(), Some(600));
    assert!(ended.starts_with("refused: "), "{ended}");
    untouched(&dest, &id, &before, "a full disk");
    // The same restore, with room, is still possible afterwards: nothing it left behind is in the way.
    assert_eq!(commit_in_child(&dest, &id, work.path(), None), "committed");

    // A job folder the server may not write in.
    let (dest, id) = staged_in("denied");
    let before = data_tree(&dest, &id);
    let job = dest.join(".backups").join(&id);
    fs::set_permissions(&job, fs::Permissions::from_mode(0o500)).unwrap();
    let denied = commit_pending(&dest, &id).unwrap_err().to_string();
    fs::set_permissions(&job, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(denied.to_lowercase().contains("permission"), "{denied}");
    untouched(&dest, &id, &before, "a missing permission");

    // Staged files changed between staging and the request.
    let (dest, id) = staged_in("altered");
    let before = data_tree(&dest, &id);
    fs::write(
        dest.join(".backups").join(&id).join("staged/data/notes.md"),
        "changed",
    )
    .unwrap();
    let altered = commit_pending(&dest, &id).unwrap_err().to_string();
    assert!(altered.contains("do not match"), "{altered}");
    untouched(&dest, &id, &before, "an altered staged file");

    // A request made twice, and one for a restore already attempted.
    let (dest, id) = staged_in("twice");
    commit_pending(&dest, &id).unwrap();
    assert!(
        commit_pending(&dest, &id)
            .unwrap_err()
            .to_string()
            .contains("already waiting")
    );
    start_pending(&dest, &ApplyOptions::default(), &|_| {}).unwrap();
    assert!(
        commit_pending(&dest, &id)
            .unwrap_err()
            .to_string()
            .contains("already attempted")
    );

    // A wrong password, a backup cut short and one with a byte flipped are refused before a staged byte is kept.
    let dest = work.path().join("refused");
    workspace(&dest, 2, "dest");
    let before = data_tree(&dest, "no-such-id");
    let bytes = fs::read(&backup).unwrap();
    let cut = work.path().join("cut.ombbackup");
    fs::write(&cut, &bytes[..bytes.len() / 2]).unwrap();
    let flipped = work.path().join("flipped.ombbackup");
    let mut changed = bytes.clone();
    changed[bytes.len() / 2] ^= 1;
    fs::write(&flipped, changed).unwrap();
    for (what, file, password) in [
        ("wrong password", &backup, "another password entirely"),
        ("cut short", &cut, PASSWORD),
        ("flipped", &flipped, PASSWORD),
    ] {
        assert!(
            stage(&dest, file, password, Some("9.9.9")).is_err(),
            "{what}"
        );
        assert_eq!(
            data_tree(&dest, "no-such-id"),
            before,
            "{what}: the workspace changed"
        );
        assert_eq!(
            fs::read_dir(dest.join(".backups")).map_or(0, Iterator::count),
            0,
            "{what}: a job folder was left"
        );
    }
}

#[test]
fn links_in_the_workspace_are_moved_never_followed() {
    let work = tempfile::tempdir().unwrap();
    let source = work.path().join("source");
    workspace(&source, 2, "source");
    let backup = export(&source);
    let outside = work.path().join("outside");
    write(&outside, "sentinel.txt", "never touched");
    write(&outside, "attachments/a.png", "never touched either");
    let dest = work.path().join("dest");
    workspace(&dest, 2, "dest");
    // The old attachments folder, a stray top-level file and a profile folder are links out of the workspace.
    fs::remove_dir_all(dest.join("attachments")).unwrap();
    symlink(outside.join("attachments"), dest.join("attachments")).unwrap();
    symlink(outside.join("sentinel.txt"), dest.join("stray.txt")).unwrap();
    symlink(&outside, dest.join("vm-home/.browser-profiles/out")).unwrap();
    let staged = stage(&dest, &backup, PASSWORD, Some("9.9.9")).unwrap();
    commit_pending(&dest, &staged.id).unwrap();
    assert_eq!(
        start_pending(&dest, &ApplyOptions::default(), &|_| {}).unwrap()["restored"],
        json!(true)
    );
    assert_eq!(
        fs::read_to_string(outside.join("sentinel.txt")).unwrap(),
        "never touched"
    );
    assert_eq!(
        fs::read_to_string(outside.join("attachments/a.png")).unwrap(),
        "never touched either"
    );
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 2);
    let safety = dest
        .join(".backups")
        .join(format!("safety-{}", staged.id))
        .join("data");
    assert!(
        fs::symlink_metadata(safety.join("attachments"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(
        fs::symlink_metadata(safety.join("stray.txt"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(
        !fs::symlink_metadata(dest.join("attachments"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read_to_string(dest.join("attachments/a.png")).unwrap(),
        "png-bytes"
    );
    // The profile folder came along as it was: its links kept as links, pointing where they pointed.
    let kept = dest.join("vm-home/.browser-profiles/out");
    assert!(
        fs::symlink_metadata(&kept)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read_link(kept).unwrap(), outside);
}

fn server(dest: &Path) -> std::process::Child {
    use std::io::Write;
    fs::create_dir_all(dest.parent().unwrap().join("home")).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_omb-backend"))
        .env_clear()
        .env("HOME", dest.parent().unwrap().join("home"))
        .env("OMB_DESKTOP_PARENT", "1")
        .env("OMB_DATA_DIR", dest)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .unwrap();
    let token = "o".repeat(43);
    writeln!(
        child.stdin.take().unwrap(),
        r#"{{"type":"openmausbot:desktop-mutation-token","token":"{token}"}}"#
    )
    .unwrap();
    child
}

#[test]
fn the_server_installs_a_waiting_restore_once_it_holds_the_lease_and_a_held_lease_is_refused() {
    let work = tempfile::tempdir().unwrap();
    let source = work.path().join("source");
    workspace(&source, 2, "source");
    let backup = export(&source);
    let dest = work.path().join("dest");
    workspace(&dest, 2, "dest");
    let staged = stage(&dest, &backup, PASSWORD, Some("9.9.9")).unwrap();
    commit_pending(&dest, &staged.id).unwrap();
    let id = staged.id;
    let before = data_tree(&dest, &id);

    let lease = omb_backend::workspace_lease::WorkspaceLease::acquire(&dest).unwrap();
    let mut refused = server(&dest);
    assert!(
        !refused.wait().unwrap().success(),
        "a server started on a workspace another process holds"
    );
    assert_eq!(data_tree(&dest, &id), before);
    assert!(dest.join(".backups/pending-restore.json").exists());
    assert!(!dest.join(".backups/restore-journal.json").exists());
    drop(lease);

    // The restored folder holds no MausBot, which the Rust server does not yet create at start: it ends there, after the restore.
    let mut started = server(&dest);
    started.wait().unwrap();
    assert!(!dest.join(".backups/pending-restore.json").exists());
    let last: Value =
        serde_json::from_str(&fs::read_to_string(dest.join(".backups/last-restore.json")).unwrap())
            .unwrap();
    assert_eq!(last["id"], json!(id));
    assert!(
        fs::read_to_string(dest.join("config.json"))
            .unwrap()
            .contains("\"source\"")
    );
}
