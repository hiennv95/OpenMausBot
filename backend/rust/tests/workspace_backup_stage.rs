#![cfg(unix)]

#[path = "../src/test_upstream.rs"]
mod test_upstream;

use omb_backend::workspace_backup::{ExportOptions, create, seal, stage};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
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

/// Pinned Node's staging of each backup into a fresh folder: whether it accepted it, and its words if not.
const NODE_STAGES: &str = r#"
import { mkdtempSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { stageWorkspaceBackup } from './server/workspace-backup.ts';
const [password, version, ...backups] = process.argv.slice(1);
const out = [];
for (const backup of backups) {
  try { await stageWorkspaceBackup(mkdtempSync(join(tmpdir(), 'omb-stage-')), backup, { password, currentAppVersion: version }); out.push({ ok: true }); }
  catch (error) { out.push({ ok: false, error: String(error.message) }); }
}
process.stdout.write(JSON.stringify(out));
"#;

const NODE_EXPORTS: &str = r#"
import { createWorkspaceBackupSnapshot } from './server/workspace-backup.ts';
const made = await createWorkspaceBackupSnapshot(process.argv[1], { password: process.argv[2], appVersion: '0.1.213' });
process.stdout.write(made.path);
"#;

fn header(name: &str, kind: u8, size: usize, link: &str) -> Vec<u8> {
    let mut block = vec![0u8; 512];
    block[..name.len()].copy_from_slice(name.as_bytes());
    let put = |block: &mut Vec<u8>, at: usize, len: usize, value: usize| {
        let text = format!("{value:0width$o}", width = len - 1);
        block[at..at + text.len()].copy_from_slice(text.as_bytes());
    };
    put(&mut block, 100, 8, if kind == b'5' { 0o700 } else { 0o600 });
    put(&mut block, 108, 8, 0);
    put(&mut block, 116, 8, 0);
    put(&mut block, 124, 12, size);
    put(&mut block, 136, 12, 0);
    block[148..156].fill(b' ');
    block[156] = kind;
    block[157..157 + link.len()].copy_from_slice(link.as_bytes());
    block[257..263].copy_from_slice(b"ustar\0");
    block[263..265].copy_from_slice(b"00");
    let sum: u32 = block.iter().map(|b| u32::from(*b)).sum();
    block[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    block
}

#[derive(Clone)]
struct Item {
    name: String,
    kind: u8,
    data: Vec<u8>,
    link: String,
}

fn file(name: &str, data: &[u8]) -> Item {
    Item {
        name: name.into(),
        kind: b'0',
        data: data.to_vec(),
        link: String::new(),
    }
}

fn dir(name: &str) -> Item {
    Item {
        name: format!("{name}/"),
        kind: b'5',
        data: Vec::new(),
        link: String::new(),
    }
}

fn tar(items: &[Item]) -> Vec<u8> {
    let mut out = Vec::new();
    for item in items {
        out.extend(header(&item.name, item.kind, item.data.len(), &item.link));
        out.extend(&item.data);
        out.resize(out.len().div_ceil(512) * 512, 0);
    }
    out.resize(out.len() + 1024, 0);
    out
}

/// A well-formed archive's parts: manifest summary and entries are derived from these data files.
struct Good {
    files: Vec<(String, Vec<u8>)>,
    summary: Value,
    manifest: Value,
}

fn good() -> Good {
    let files = vec![
        ("attachments/a.txt".to_owned(), b"hello".to_vec()),
        ("config.json".to_owned(), b"{}".to_vec()),
    ];
    let mut entries =
        vec![json!({"path": "attachments", "type": "directory", "size": 0, "mode": 0o700})];
    for (path, data) in &files {
        entries.push(json!({"path": path, "type": "file", "size": data.len(), "mode": 0o600, "sha256": format!("{:x}", Sha256::digest(data))}));
    }
    let summary = json!({
        "format": "openmaus.workspace-backup", "version": 1, "id": "11111111-1111-4111-8111-111111111111",
        "createdAt": "2026-12-22T00:00:00.000Z", "appVersion": "0.1.213", "files": 2, "directories": 1, "bytes": 7,
        "bots": 0, "groups": 0, "threads": 0, "messages": 0, "exclusions": [], "warnings": [],
    });
    let manifest = json!({"summary": summary, "sourceDataDir": "/home/a/.openmausbot", "clientState": {}, "entries": entries});
    Good {
        files,
        summary,
        manifest,
    }
}

fn items(good: &Good, manifest: &Value) -> Vec<Item> {
    let mut items = vec![
        file("manifest.json", manifest.to_string().as_bytes()),
        dir("data"),
        dir("data/attachments"),
    ];
    for (path, data) in &good.files {
        items.push(file(&format!("data/{path}"), data));
    }
    items
}

struct Case {
    name: &'static str,
    path: PathBuf,
    password: &'static str,
    version: Option<&'static str>,
}

fn sealed(dir: &Path, name: &str, plain: &[u8]) -> PathBuf {
    let path = dir.join(format!("{name}.ombbackup"));
    seal(PASSWORD, &mut &plain[..], &path, [3; 16], [4; 12]).unwrap();
    path
}

fn node_answers(cases: &[Case]) -> Vec<Value> {
    let mut args = vec![PASSWORD, "9.9.9"];
    let paths: Vec<String> = cases
        .iter()
        .map(|c| c.path.to_string_lossy().into_owned())
        .collect();
    args.extend(paths.iter().map(String::as_str));
    // one process per distinct password/version, so the answers stay in case order
    let mut out = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        let one = [
            case.password,
            case.version.unwrap_or("9.9.9"),
            paths[index].as_str(),
        ];
        out.push(
            serde_json::from_str::<Vec<Value>>(&node(NODE_STAGES, &one))
                .unwrap()
                .remove(0),
        );
    }
    out
}

fn snapshot_of(root: &Path) -> Vec<String> {
    let mut seen = Vec::new();
    for entry in fs::read_dir(root).unwrap() {
        seen.push(entry.unwrap().file_name().to_string_lossy().into_owned());
    }
    seen.sort();
    seen
}

#[test]
fn rust_stages_what_node_stages_and_refuses_what_node_refuses() {
    let work = tempfile::tempdir().unwrap();
    let archives = work.path().join("archives");
    fs::create_dir(&archives).unwrap();
    let base = good();
    let mut cases: Vec<Case> = Vec::new();
    let mut add = |name: &'static str, plain: Vec<u8>| {
        cases.push(Case {
            name,
            path: sealed(&archives, name, &plain),
            password: PASSWORD,
            version: None,
        });
    };
    add("good", tar(&items(&base, &base.manifest)));

    let mut with = |name: &'static str, change: &dyn Fn(&mut Good, &mut Value, &mut Vec<Item>)| {
        let mut g = good();
        let mut manifest = g.manifest.clone();
        let mut list = items(&g, &manifest);
        change(&mut g, &mut manifest, &mut list);
        list[0] = file("manifest.json", manifest.to_string().as_bytes());
        cases.push(Case {
            name,
            path: sealed(&archives, name, &tar(&list)),
            password: PASSWORD,
            version: None,
        });
    };
    with("path-escape", &|_, _, l| {
        l.push(file("data/../../evil", b"x"))
    });
    with("absolute-path", &|_, _, l| l.push(file("/etc/evil", b"x")));
    with("backslash", &|_, _, l| l.push(file("data/a\\b", b"x")));
    with("colon", &|_, _, l| l.push(file("data/a:b", b"x")));
    with("device-name", &|_, _, l| l.push(file("data/CON", b"x")));
    with("other-root", &|_, _, l| l.push(file("other/x", b"x")));
    with("symlink", &|_, _, l| {
        l.push(Item {
            name: "data/link".into(),
            kind: b'2',
            data: vec![],
            link: "/etc/passwd".into(),
        })
    });
    with("hardlink", &|_, _, l| {
        l.push(Item {
            name: "data/hard".into(),
            kind: b'1',
            data: vec![],
            link: "data/config.json".into(),
        })
    });
    with("char-device", &|_, _, l| {
        l.push(Item {
            name: "data/dev".into(),
            kind: b'3',
            data: vec![],
            link: String::new(),
        })
    });
    with("fifo", &|_, _, l| {
        l.push(Item {
            name: "data/fifo".into(),
            kind: b'6',
            data: vec![],
            link: String::new(),
        })
    });
    with("duplicate-entry", &|_, _, l| {
        l.push(file("data/config.json", b"{}"))
    });
    with("case-twin", &|_, _, l| {
        l.push(file("data/CONFIG.json", b"{}"))
    });
    with("no-manifest", &|_, _, l| {
        l.remove(0);
    });
    with("no-data-dir", &|_, _, l| {
        l.remove(1);
    });
    with("missing-parent", &|_, _, l| {
        l.push(file("data/nowhere/x", b"x"))
    });
    with("missing-file", &|_, _, l| {
        l.pop();
    });
    with("extra-file", &|_, _, l| {
        l.push(file("data/extra.txt", b"x"))
    });
    with("changed-contents", &|_, _, l| {
        l.last_mut().unwrap().data = b"{ }".to_vec();
    });
    with("wrong-checksum", &|_, m, _| {
        m["entries"][1]["sha256"] = json!("0".repeat(64))
    });
    with("wrong-size", &|_, m, _| m["entries"][1]["size"] = json!(6));
    with("bad-mode", &|_, m, _| {
        m["entries"][1]["mode"] = json!(0o644)
    });
    with("wrong-version", &|_, m, _| {
        m["summary"]["version"] = json!(2)
    });
    with("wrong-format", &|_, m, _| {
        m["summary"]["format"] = json!("other")
    });
    with("unknown-manifest-key", &|_, m, _| m["extra"] = json!(1));
    with("unknown-summary-key", &|_, m, _| {
        m["summary"]["extra"] = json!(1)
    });
    with("relative-source", &|_, m, _| {
        m["sourceDataDir"] = json!("relative/dir")
    });
    with("bytes-mismatch", &|_, m, _| {
        m["summary"]["bytes"] = json!(8)
    });
    with("roster-mismatch", &|_, m, _| {
        m["summary"]["bots"] = json!(1)
    });
    with("not-portable-config", &|_, _, l| {
        l.last_mut().unwrap().data = br#"{"computerName":"x"}"#.to_vec()
    });
    with("duplicate-manifest-path", &|_, m, _| {
        let e = m["entries"][1].clone();
        m["entries"].as_array_mut().unwrap().push(e);
    });
    with("bad-client-state", &|_, m, _| {
        m["clientState"] = json!({"unknown-key": "x"})
    });

    cases.push(Case {
        name: "wrong-password",
        path: archives.join("good.ombbackup"),
        password: "another password!",
        version: None,
    });
    cases.push(Case {
        name: "newer-version",
        path: archives.join("good.ombbackup"),
        password: PASSWORD,
        version: Some("0.1.100"),
    });
    let good_bytes = fs::read(archives.join("good.ombbackup")).unwrap();
    let write = |name: &'static str, bytes: &[u8]| {
        let path = archives.join(format!("{name}.ombbackup"));
        fs::write(&path, bytes).unwrap();
        Case {
            name,
            path,
            password: PASSWORD,
            version: None,
        }
    };
    cases.push(write("truncated", &good_bytes[..good_bytes.len() - 1]));
    cases.push(write("cut-in-half", &good_bytes[..good_bytes.len() / 2]));
    let mut flipped = good_bytes.clone();
    flipped[70] ^= 1;
    cases.push(write("bit-flip", &flipped));
    cases.push(write(
        "not-a-backup",
        b"hello world, this is not a backup file at all, not even close",
    ));
    let sparse = archives.join("oversized.ombbackup");
    let handle = fs::File::create(&sparse).unwrap();
    handle
        .set_len(50 * 1024 * 1024 * 1024 + 300 * 1024 * 1024)
        .unwrap();
    cases.push(Case {
        name: "oversized",
        path: sparse,
        password: PASSWORD,
        version: None,
    });
    let plain = tar(&items(&base, &base.manifest));
    let mut bad_sum = plain.clone();
    bad_sum[10] ^= 1;
    cases.push(Case {
        name: "tar-bad-checksum",
        path: sealed(&archives, "tar-bad-checksum", &bad_sum),
        password: PASSWORD,
        version: None,
    });
    cases.push(Case {
        name: "tar-cut-short",
        path: sealed(&archives, "tar-cut-short", &plain[..plain.len() - 2000]),
        password: PASSWORD,
        version: None,
    });
    let mut gz = vec![0x1f, 0x8b, 8, 0];
    gz.resize(600, 0);
    cases.push(Case {
        name: "gzip-payload",
        path: sealed(&archives, "gzip-payload", &gz),
        password: PASSWORD,
        version: None,
    });

    let from_node = node_answers(&cases);
    let live = work.path().join("live");
    fs::create_dir(&live).unwrap();
    fs::write(live.join("config.json"), "{}").unwrap();
    let before = snapshot_of(&live);
    let mut mismatches = Vec::new();
    for (case, node) in cases.iter().zip(&from_node) {
        let answer = stage(
            &live,
            &case.path,
            case.password,
            Some(case.version.unwrap_or("9.9.9")),
        );
        let rust_ok = answer.is_ok();
        if rust_ok != (node["ok"] == true) {
            mismatches.push(format!(
                "{}: Node {node}, Rust {}",
                case.name,
                answer
                    .map(|_| "staged".to_owned())
                    .unwrap_or_else(|e| e.to_string())
            ));
        } else if let Err(error) = answer {
            let (rust, theirs) = (
                error.to_string(),
                node["error"].as_str().unwrap_or_default(),
            );
            if !theirs.contains("ENOENT")
                && !theirs.contains("TAR_")
                && rust != theirs
                && !["case-twin", "duplicate-manifest-path"].contains(&case.name)
            {
                mismatches.push(format!(
                    "{}: words differ. Node {theirs:?}, Rust {rust:?}",
                    case.name
                ));
            }
        }
        let jobs = fs::read_dir(live.join(".backups"))
            .map(|d| d.count())
            .unwrap_or(0);
        if rust_ok {
            fs::remove_dir_all(live.join(".backups")).unwrap();
        } else if jobs != 0 {
            mismatches.push(format!(
                "{}: a refused backup left {jobs} job folder(s)",
                case.name
            ));
            fs::remove_dir_all(live.join(".backups")).unwrap();
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    assert_eq!(fs::read_dir(live.join(".backups")).unwrap().count(), 0);
    fs::remove_dir(live.join(".backups")).unwrap();
    assert_eq!(fs::read_to_string(live.join("config.json")).unwrap(), "{}");
    assert_eq!(
        snapshot_of(&live),
        before,
        "a refused backup left something in the workspace"
    );
    assert_eq!(base.summary["files"], 2);
}

#[test]
fn rust_stages_a_backup_pinned_node_made_and_one_rust_made() {
    let work = tempfile::tempdir().unwrap();
    let (a, b) = (work.path().join("a"), work.path().join("b"));
    for root in [&a, &b] {
        fs::create_dir(root).unwrap();
        fs::write(
            root.join("config.json"),
            r#"{"language":"vi","features":{"browser":true}}"#,
        )
        .unwrap();
        fs::write(root.join("bots.json"), r#"[{"id":"bot-1","name":"One"}]"#).unwrap();
        fs::write(root.join("groups.json"), "[]").unwrap();
        fs::write(
            root.join("webhooks.json"),
            r#"{"webhooks":[{"id":"w","secretHash":"h"}]}"#,
        )
        .unwrap();
        fs::create_dir_all(root.join(format!(
            "workspaces/bot-1/{}/{}",
            "d".repeat(60),
            "e".repeat(60)
        )))
        .unwrap();
        fs::write(
            root.join(format!(
                "workspaces/bot-1/{}/{}/deep.txt",
                "d".repeat(60),
                "e".repeat(60)
            )),
            "long",
        )
        .unwrap();
        let db = rusqlite::Connection::open(root.join("messages.db")).unwrap();
        db.execute_batch("CREATE TABLE messages (id INTEGER PRIMARY KEY, thread_id TEXT, body TEXT); CREATE TABLE thread_state (thread_id TEXT PRIMARY KEY); INSERT INTO messages (thread_id, body) VALUES ('t1','x'),('t2','y');").unwrap();
    }
    let from_node = node(NODE_EXPORTS, &[a.to_str().unwrap(), PASSWORD]);
    let from_rust = create(
        &b,
        &ExportOptions {
            password: PASSWORD,
            app_version: "0.1.213",
            client_state: Default::default(),
        },
    )
    .unwrap()
    .path;
    for (who, backup) in [("Node", PathBuf::from(from_node)), ("Rust", from_rust)] {
        let destination = work.path().join(format!("into-{who}"));
        fs::create_dir(&destination).unwrap();
        let staged = stage(&destination, &backup, PASSWORD, Some("9.9.9"))
            .unwrap_or_else(|e| panic!("{who}: {e}"));
        let data = destination
            .join(".backups")
            .join(&staged.id)
            .join("staged/data");
        assert_eq!(
            fs::read_to_string(data.join("config.json")).unwrap(),
            r#"{"language":"vi","features":{"browser":true}}"#,
            "{who}"
        );
        assert!(data.join("messages.db").exists());
        assert!(
            !destination
                .join(".backups")
                .join(&staged.id)
                .join("archive.tar")
                .exists(),
            "plaintext archive left behind"
        );
    }
}
