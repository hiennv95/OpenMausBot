#![cfg(unix)]

#[path = "../src/test_upstream.rs"]
mod test_upstream;

use omb_backend::workspace_backup::{BackupError, open, seal};
use sha2::{Digest, Sha256};
use std::fs;
use std::os::unix::fs::symlink;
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

fn sha256(path: &Path) -> String {
    format!("{:x}", Sha256::digest(fs::read(path).unwrap()))
}

fn bytes(len: usize) -> Vec<u8> {
    let mut state = 0x2545_f491_4f6c_dd1du64;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 32) as u8
        })
        .collect()
}

/// Node's own decryption (server/workspace-backup.ts decryptArchive), minus the streams.
const NODE_OPENS: &str = r#"
import { createHash, createDecipheriv, scryptSync } from 'node:crypto';
import { readFileSync } from 'node:fs';
const [file, password] = process.argv.slice(1);
const all = readFileSync(file), header = all.subarray(0, 44), tag = all.subarray(all.length - 16);
const key = scryptSync(password, header.subarray(16, 32), 32, { N: 131072, r: 8, p: 1, maxmem: 256 * 1024 ** 2 });
const d = createDecipheriv('aes-256-gcm', key, header.subarray(32));
d.setAAD(header); d.setAuthTag(tag);
const plain = Buffer.concat([d.update(all.subarray(44, all.length - 16)), d.final()]);
process.stdout.write(createHash('sha256').update(plain).digest('hex'));
"#;

/// Node's own backup of a small workspace, made by the pinned server code.
const NODE_SEALS: &str = r#"
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { createWorkspaceBackupSnapshot } from './server/workspace-backup.ts';
const dir = process.argv[1];
writeFileSync(join(dir, 'config.json'), '{}');
writeFileSync(join(dir, 'bots.json'), '[]');
writeFileSync(join(dir, 'groups.json'), '[]');
mkdirSync(join(dir, 'attachments'));
writeFileSync(join(dir, 'attachments', 'a.txt'), 'hello');
const made = await createWorkspaceBackupSnapshot(dir, { password: process.argv[2] });
process.stdout.write(made.path);
"#;

#[test]
fn rust_opens_what_pinned_node_sealed() {
    let work = tempfile::tempdir().unwrap();
    let data = work.path().join("data");
    fs::create_dir(&data).unwrap();
    let made = node(NODE_SEALS, &[data.to_str().unwrap(), PASSWORD]);
    let staging = work.path().join("plain.tar");
    open(Path::new(&made), PASSWORD, &staging).unwrap();
    let node_hash = node(NODE_OPENS, &[&made, PASSWORD]);
    assert_eq!(sha256(&staging), node_hash);
    let tar = fs::read(&staging).unwrap();
    assert!(tar.starts_with(b"manifest.json"));
}

#[test]
fn pinned_node_opens_what_rust_sealed() {
    let work = tempfile::tempdir().unwrap();
    for (name, len) in [
        ("empty", 0),
        ("partial", 1_048_576 + 17),
        ("whole", 2 * 1_048_576),
    ] {
        let plain = bytes(len);
        let path = work.path().join(format!("{name}.ombbackup"));
        seal(PASSWORD, &mut plain.as_slice(), &path, [7; 16], [9; 12]).unwrap();
        assert_eq!(
            node(NODE_OPENS, &[path.to_str().unwrap(), PASSWORD]),
            format!("{:x}", Sha256::digest(&plain)),
            "{name}"
        );
        let staging = work.path().join(format!("{name}.tar"));
        open(&path, PASSWORD, &staging).unwrap();
        assert_eq!(fs::read(&staging).unwrap(), plain, "{name}");
    }
}

#[test]
fn a_backup_that_cannot_be_trusted_is_refused_and_leaves_no_plaintext() {
    let work = tempfile::tempdir().unwrap();
    let good = work.path().join("good.ombbackup");
    seal(
        PASSWORD,
        &mut bytes(5000).as_slice(),
        &good,
        [1; 16],
        [2; 12],
    )
    .unwrap();
    let original = fs::read(&good).unwrap();
    let staging = work.path().join("plain.tar");
    let refuse = |content: &[u8], password: &str| {
        let file = work.path().join("try.ombbackup");
        let _ = fs::remove_file(&file);
        fs::write(&file, content).unwrap();
        let error = open(&file, password, &staging).unwrap_err();
        assert!(!staging.exists(), "plaintext left behind");
        error.to_string()
    };
    let damaged =
        "The backup password is incorrect, or the backup file is damaged. Nothing was restored.";
    assert_eq!(refuse(&original, "another password!"), damaged);
    for at in [20, 40, 60, original.len() - 1] {
        let mut flipped = original.clone();
        flipped[at] ^= 1;
        let message = refuse(&flipped, PASSWORD);
        assert_eq!(
            message,
            if at < 16 {
                "This is not a supported encrypted workspace backup."
            } else {
                damaged
            },
            "byte {at}"
        );
    }
    assert_eq!(refuse(&original[..original.len() - 1], PASSWORD), damaged);
    assert_eq!(refuse(&original[..2000], PASSWORD), damaged);
    assert_eq!(
        refuse(&original[..59], PASSWORD),
        "Invalid or oversized workspace backup file."
    );
    let mut foreign = original.clone();
    foreign[0] = b'X';
    assert_eq!(
        refuse(&foreign, PASSWORD),
        "This is not a supported encrypted workspace backup."
    );
    assert_eq!(
        refuse(&original, "short"),
        "Use a backup password of at least 12 characters (at most 1024 bytes)."
    );
    let link = work.path().join("link.ombbackup");
    symlink(&good, &link).unwrap();
    assert!(matches!(
        open(&link, PASSWORD, &staging),
        Err(BackupError::Io(_))
    ));
    assert!(!staging.exists());
    assert_eq!(fs::read(&good).unwrap(), original);
}
