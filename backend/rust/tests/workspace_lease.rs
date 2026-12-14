#![cfg(unix)]

#[path = "../src/test_upstream.rs"]
mod test_upstream;

use omb_backend::workspace_lease::WorkspaceLease;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;

const LEASE: &str = "openmausbot-server.lease";
const ORACLE: &str = r#"
import { acquireDataDirLease } from './electron/data-dir-lease.mjs';
const [path, expected] = process.argv.slice(1);
if (expected === "race") {
  console.log("ready");
  await new Promise((resolve) => process.stdin.once("data", resolve));
  process.stdin.pause();
}
let lease;
try {
  lease = acquireDataDirLease(path);
} catch (error) {
  if (expected === "busy" && /already using this data directory.*process/.test(error.message)) process.exit(0);
  if (expected === "race" && /already using this data directory|already being recovered/.test(error.message)) {
    console.log("busy");
    process.exit(0);
  }
  throw error;
}
if (expected === "busy") {
  lease.release();
  throw new Error("Node acquired a workspace held by Rust");
}
if (expected === "hold" || expected === "race") {
  console.log("acquired");
  process.stdin.resume();
  process.stdin.once("end", () => lease.release());
} else {
  lease.release();
}
"#;

fn node(path: &Path, mode: &str) -> Command {
    let mut command = Command::new("node");
    command
        .args(["--input-type=module", "-e", ORACLE])
        .arg(path)
        .arg(mode)
        .current_dir(test_upstream::root());
    command
}

struct NodeHolder(Child);

impl Drop for NodeHolder {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

fn node_holder(directory: &Path) -> NodeHolder {
    let mut holder = NodeHolder(
        node(directory, "hold")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut ready = String::new();
    BufReader::new(holder.0.stdout.take().unwrap())
        .read_line(&mut ready)
        .unwrap();
    assert_eq!(ready.trim(), "acquired");
    holder
}

fn expect_busy(directory: &Path) {
    match WorkspaceLease::acquire(directory) {
        Err(error) => assert_eq!(error.kind(), ErrorKind::AlreadyExists),
        Ok(_) => panic!("Rust acquired an owned workspace"),
    }
}

#[test]
fn rust_and_node_exclude_each_other_and_release_for_switchback() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = fixture.path();
    let path = directory.join(LEASE);
    let mut upstream = node_holder(directory);
    let original = fs::read(&path).unwrap();
    expect_busy(directory);
    assert_eq!(fs::read(&path).unwrap(), original);
    drop(upstream.0.stdin.take());
    assert!(upstream.0.wait().unwrap().success());

    let lease = WorkspaceLease::acquire(directory).unwrap();
    assert_eq!(lease.directory(), directory.canonicalize().unwrap());
    let original = fs::read(&path).unwrap();
    let owner: serde_json::Value = serde_json::from_slice(&original).unwrap();
    assert_eq!(owner["pid"], std::process::id());
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::read_dir(directory).unwrap().count(),
        1,
        "candidate must be removed"
    );
    expect_busy(directory);
    assert!(node(directory, "busy").status().unwrap().success());
    assert_eq!(fs::read(&path).unwrap(), original);
    drop(lease);
    assert!(!path.exists());
    assert!(node(directory, "free").status().unwrap().success());
}

#[test]
fn corrupt_and_delegated_leases_are_never_claimed_by_rust() {
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join(LEASE);
    fs::write(&path, "corrupt").unwrap();
    expect_busy(fixture.path());
    assert_eq!(fs::read_to_string(&path).unwrap(), "corrupt");

    let child = fixture.path().join(".openmausbot-server-child");
    fs::remove_file(&path).unwrap();
    fs::create_dir(&child).unwrap();
    fs::write(child.join(LEASE), "existing child").unwrap();
    expect_busy(fixture.path());
    assert!(!path.exists());
    assert_eq!(
        fs::read_to_string(child.join(LEASE)).unwrap(),
        "existing child"
    );
}

#[test]
fn release_preserves_a_changed_owner_record() {
    let fixture = tempfile::tempdir().unwrap();
    let lease = WorkspaceLease::acquire(fixture.path()).unwrap();
    let path = fixture.path().join(LEASE);
    fs::remove_file(&path).unwrap();
    fs::write(&path, "replacement").unwrap();
    drop(lease);
    assert_eq!(fs::read_to_string(path).unwrap(), "replacement");
}

#[test]
#[ignore = "fixture subprocess"]
fn lease_crash_worker() {
    let directory = std::env::var_os("OMB_LEASE_CRASH_FIXTURE").expect("isolated fixture");
    let _lease = WorkspaceLease::acquire(Path::new(&directory)).unwrap();
    std::process::exit(0);
}

#[test]
fn node_reclaims_the_complete_lease_left_after_rust_crashes() {
    let fixture = tempfile::tempdir().unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "lease_crash_worker"])
        .env("OMB_LEASE_CRASH_FIXTURE", fixture.path())
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    let path = fixture.path().join(LEASE);
    assert!(path.is_file());
    assert!(node(fixture.path(), "free").status().unwrap().success());
    assert!(!path.exists());
    let _after_recovery = WorkspaceLease::acquire(fixture.path()).unwrap();
}

#[test]
fn rust_reclaims_a_node_crash_and_excludes_competing_writers() {
    let fixture = tempfile::tempdir().unwrap();
    let mut upstream = node_holder(fixture.path());
    upstream.0.kill().unwrap();
    upstream.0.wait().unwrap();

    let barrier = std::sync::Barrier::new(3);
    let [first, second] = thread::scope(|scope| {
        let acquire = || {
            barrier.wait();
            WorkspaceLease::acquire(fixture.path())
        };
        let first = scope.spawn(acquire);
        let second = scope.spawn(acquire);
        barrier.wait();
        [first.join().unwrap(), second.join().unwrap()]
    });
    let winner = match (first, second) {
        (Ok(winner), Err(error)) | (Err(error), Ok(winner)) => {
            assert_eq!(error.kind(), ErrorKind::AlreadyExists);
            winner
        }
        _ => panic!("exactly one lease contender must acquire"),
    };
    assert!(node(fixture.path(), "busy").status().unwrap().success());
    drop(winner);
    assert!(node(fixture.path(), "free").status().unwrap().success());
}

#[test]
fn rust_waits_for_a_node_reaper_and_recovers_its_interrupted_election() {
    use sha2::{Digest, Sha256};

    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join(LEASE);
    let mut holder = node_holder(fixture.path());
    holder.0.kill().unwrap();
    holder.0.wait().unwrap();
    let stale = fs::read(&path).unwrap();
    let stale_record: serde_json::Value = serde_json::from_slice(&stale).unwrap();
    let target = stale_record["token"].as_str().unwrap();

    let reaper_fixture = tempfile::tempdir().unwrap();
    let mut reaper = node_holder(reaper_fixture.path());
    let mut elected: serde_json::Value =
        serde_json::from_slice(&fs::read(reaper_fixture.path().join(LEASE)).unwrap()).unwrap();
    elected["targetToken"] = serde_json::json!(target);
    let election = fixture.path().join(format!("{LEASE}.reap-{target}"));
    let election_contents = serde_json::to_vec(&elected).unwrap();
    fs::write(&election, &election_contents).unwrap();

    expect_busy(fixture.path());
    assert_eq!(fs::read(&path).unwrap(), stale);
    assert_eq!(fs::read(&election).unwrap(), election_contents);
    reaper.0.kill().unwrap();
    reaper.0.wait().unwrap();

    let lease = WorkspaceLease::acquire(fixture.path()).unwrap();
    assert_eq!(fs::read(&election).unwrap(), election_contents);
    let digest = format!(
        "{:x}",
        Sha256::digest(elected["token"].as_str().unwrap().as_bytes())
    );
    let successor = fixture
        .path()
        .join(format!("{LEASE}.reap-{target}-{}", &digest[..32]));
    let accepted: serde_json::Value =
        serde_json::from_slice(&fs::read(successor).unwrap()).unwrap();
    assert_eq!(accepted["targetToken"], target);
    assert_eq!(accepted["pid"], std::process::id());
    assert!(node(fixture.path(), "busy").status().unwrap().success());
    drop(lease);
    assert!(node(fixture.path(), "free").status().unwrap().success());
}

#[test]
fn rust_preserves_foreign_and_unverifiable_lease_records() {
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join(LEASE);
    let mut holder = node_holder(fixture.path());
    holder.0.kill().unwrap();
    holder.0.wait().unwrap();
    let base: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let mut unknown_boot = base.clone();
    unknown_boot.as_object_mut().unwrap().remove("boot");
    let mut foreign = base;
    foreign["host"] = serde_json::json!("foreign-host");
    foreign["boot"] = serde_json::json!("foreign-boot");
    foreign["machine"] = serde_json::json!("00000000000000000000000000000000");
    for record in [unknown_boot, foreign] {
        let contents = serde_json::to_vec(&record).unwrap();
        fs::write(&path, &contents).unwrap();
        expect_busy(fixture.path());
        assert_eq!(fs::read(&path).unwrap(), contents);
    }
}

#[test]
fn simultaneous_node_and_rust_recovery_admit_one_writer() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = fixture.path();
    let mut stale = node_holder(directory);
    stale.0.kill().unwrap();
    stale.0.wait().unwrap();

    let mut contender = NodeHolder(
        node(directory, "race")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut output = BufReader::new(contender.0.stdout.take().unwrap());
    let mut ready = String::new();
    output.read_line(&mut ready).unwrap();
    assert_eq!(ready.trim(), "ready");

    let barrier = std::sync::Barrier::new(2);
    let rust = thread::scope(|scope| {
        let contender_rust = scope.spawn(|| {
            barrier.wait();
            WorkspaceLease::acquire(directory)
        });
        contender
            .0
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"go\n")
            .unwrap();
        barrier.wait();
        contender_rust.join().unwrap()
    });
    let mut result = String::new();
    output.read_line(&mut result).unwrap();
    match rust {
        Ok(lease) => {
            assert_eq!(result.trim(), "busy");
            let record: serde_json::Value =
                serde_json::from_slice(&fs::read(directory.join(LEASE)).unwrap()).unwrap();
            assert_eq!(record["pid"], std::process::id());
            drop(lease);
        }
        Err(error) => {
            assert_eq!(error.kind(), ErrorKind::AlreadyExists);
            assert_eq!(result.trim(), "acquired");
            expect_busy(directory);
        }
    }
    drop(contender.0.stdin.take());
    assert!(contender.0.wait().unwrap().success());
    assert!(!directory.join(LEASE).exists());
}
