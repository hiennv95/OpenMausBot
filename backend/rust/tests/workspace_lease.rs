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
use std::time::{Duration, Instant};

const LEASE: &str = "openmausbot-server.lease";
const DELEGATION: &str = "OPENMAUSBOT_INTERNAL_DATA_DIR_LEASE";
const DELEGATED_DIR: &str = ".openmausbot-server-child";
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
  if (expected === "orphan" && /previous server process .* still shutting down/.test(error.message)) process.exit(0);
  if (expected === "race" && /already using this data directory|already being recovered/.test(error.message)) {
    console.log("busy");
    process.exit(0);
  }
  throw error;
}
if (expected === "busy" || expected === "orphan") {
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

const DELEGATED_ORACLE: &str = r#"
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { acquireDataDirLease } from './electron/data-dir-lease.mjs';

const [path, rust] = process.argv.slice(1);
const capability = 'OPENMAUSBOT_INTERNAL_DATA_DIR_LEASE';
const parentPath = join(path, 'openmausbot-server.lease');
const childPath = join(path, '.openmausbot-server-child', 'openmausbot-server.lease');
const initialParent = acquireDataDirLease(path);
const stale = initialParent.utilityServerLeaseEnvironment();
initialParent.release();
const parent = acquireDataDirLease(path);
const delegation = parent.utilityServerLeaseEnvironment();
const original = readFileSync(parentPath);
const rustArgs = ['--ignored', '--exact', 'delegated_lease_worker'];
const rustEnv = (mode, authorization = delegation) => ({
  ...process.env, ...authorization, OMB_LEASE_CRASH_FIXTURE: path, OMB_LEASE_WORKER_MODE: mode,
});
const runRust = (mode, authorization) => {
  const result = spawnSync(rust, rustArgs, {
    env: rustEnv(mode, authorization), encoding: 'utf8', timeout: 10000,
  });
  assert.ifError(result.error);
  assert.equal(result.status, 0, result.stdout + result.stderr);
  const token = (authorization ?? delegation)[capability].split(':').at(-1);
  assert.ok(!result.stdout.includes(token));
  assert.ok(!result.stderr.includes(token));
};
const runNode = (mode) => {
  const result = spawnSync(process.execPath, ['--input-type=module', '-e', `
    import assert from 'node:assert/strict';
    import { acquireDataDirLeaseForProcess } from './electron/data-dir-lease.mjs';
    const [directory, mode] = process.argv.slice(1);
    if (mode === 'busy') {
      assert.throws(() => acquireDataDirLeaseForProcess(directory), /already using this data directory/);
    } else {
      const lease = acquireDataDirLeaseForProcess(directory);
      assert.equal(lease.delegated, true);
      if (mode === 'release') assert.equal(lease.release(), true);
    }
  `, path, mode], { env: { ...process.env, ...delegation }, encoding: 'utf8', timeout: 10000 });
  assert.ifError(result.error);
  assert.equal(result.status, 0, result.stdout + result.stderr);
  return result.pid;
};

runRust('reject', stale);
runRust('reject', { ...delegation, [capability]: 'fixture-malformed-delegation' });
assert.equal(existsSync(childPath), false);
assert.deepEqual(readFileSync(parentPath), original);

const deadNode = runNode('crash');
assert.equal(JSON.parse(readFileSync(childPath)).pid, deadNode);
const rustChild = spawn(rust, rustArgs, {
  env: rustEnv('hold'), stdio: ['pipe', 'pipe', 'inherit'],
});
const exited = once(rustChild, 'exit');
const output = createInterface({ input: rustChild.stdout });
const ready = new Promise((resolve) => {
  output.on('line', (line) => { if (line === 'delegated') resolve(); });
});
const deadline = setTimeout(() => rustChild.kill('SIGKILL'), 10000);
try {
  assert.equal(await Promise.race([ready, exited]), undefined, 'Rust exited before claiming the child lease');
  const active = readFileSync(childPath);
  assert.equal(JSON.parse(active).pid, rustChild.pid);
  runNode('busy');
  runRust('busy');
  assert.throws(() => parent.release(), /still shutting down/);
  assert.deepEqual(readFileSync(childPath), active);
  assert.deepEqual(readFileSync(parentPath), original);
} finally {
  clearTimeout(deadline);
  rustChild.kill('SIGKILL');
  await exited;
  output.close();
}
assert.deepEqual(await exited, [null, 'SIGKILL']);
assert.equal(JSON.parse(readFileSync(childPath)).pid, rustChild.pid);
runNode('release');
assert.equal(existsSync(childPath), false);
runRust('release');
assert.equal(existsSync(childPath), false);
assert.deepEqual(readFileSync(parentPath), original);
assert.equal(parent.release(), true);
assert.equal(existsSync(parentPath), false);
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
#[ignore = "fixture subprocess"]
fn delegated_lease_worker() {
    let directory = std::env::var_os("OMB_LEASE_CRASH_FIXTURE").expect("isolated fixture");
    let directory = Path::new(&directory);
    let capability = std::env::var(DELEGATION).expect("fixture delegation");
    let mode = std::env::var("OMB_LEASE_WORKER_MODE").unwrap();
    let lease = WorkspaceLease::acquire_delegated(directory, &capability);
    let expected = match mode.as_str() {
        "reject" => Some(ErrorKind::PermissionDenied),
        "busy" => Some(ErrorKind::AlreadyExists),
        "hold" | "hold-orphan" | "release" => None,
        _ => panic!("unknown lease fixture mode"),
    };
    if let Some(expected) = expected {
        assert_eq!(lease.err().map(|error| error.kind()), Some(expected));
        return;
    }
    let lease = lease.unwrap();
    assert_eq!(lease.directory(), directory.canonicalize().unwrap());
    if mode == "hold" {
        std::io::stdout().lock().write_all(b"delegated\n").unwrap();
        std::io::stdin()
            .lock()
            .read_line(&mut String::new())
            .unwrap();
    } else if mode == "hold-orphan" {
        std::io::stdout().lock().write_all(b"delegated\n").unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        let release = directory.join("release-orphan");
        while directory.is_dir() && !release.exists() {
            assert!(Instant::now() < deadline, "orphan fixture timed out");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn pinned_node_parent_and_rust_child_preserve_exclusion_and_recover_each_other() {
    let fixture = tempfile::tempdir().unwrap();
    let status = Command::new("node")
        .args(["--input-type=module", "-e", DELEGATED_ORACLE])
        .arg(fixture.path())
        .arg(std::env::current_exe().unwrap())
        .current_dir(test_upstream::root())
        .status()
        .unwrap();
    assert!(status.success());
    let lease = WorkspaceLease::acquire(fixture.path()).unwrap();
    drop(lease);
    assert!(node(fixture.path(), "free").status().unwrap().success());
}

#[test]
#[ignore = "requires OMB_TEST_ELECTRON_BINARY and a desktop session"]
fn electron_can_delegate_directly_but_not_through_the_node_utility_process() {
    let fixture = tempfile::tempdir().unwrap();
    let electron = std::env::var_os("OMB_TEST_ELECTRON_BINARY").expect("Electron runtime binary");
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/electron-delegated-lease.cjs");
    let status = Command::new(electron)
        .arg(script)
        .env("OMB_VERIFY_UPSTREAM_SOURCE", test_upstream::root())
        .env("OMB_TEST_ELECTRON_LEASE_ROOT", fixture.path())
        .env(
            "OMB_TEST_RUST_LEASE_WORKER",
            std::env::current_exe().unwrap(),
        )
        .status()
        .unwrap();
    assert!(status.success());
    assert!(!fixture.path().join("workspace").join(LEASE).exists());
}

#[test]
fn rust_rejects_valid_delegation_from_a_live_process_that_is_not_its_parent() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = fixture.path();
    let path = directory.join(LEASE);
    let mut upstream = node_holder(directory);
    let original = fs::read(&path).unwrap();
    let record: serde_json::Value = serde_json::from_slice(&original).unwrap();
    let capability = format!(
        "v1:{}:{}",
        upstream.0.id(),
        record["token"].as_str().unwrap()
    );
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "delegated_lease_worker"])
        .env("OMB_LEASE_CRASH_FIXTURE", directory)
        .env("OMB_LEASE_WORKER_MODE", "reject")
        .env(DELEGATION, capability)
        .status()
        .unwrap();
    assert!(status.success());
    assert!(!directory.join(DELEGATED_DIR).join(LEASE).exists());
    assert_eq!(fs::read(path).unwrap(), original);
    drop(upstream.0.stdin.take());
    assert!(upstream.0.wait().unwrap().success());
}

#[test]
fn orphaned_rust_child_blocks_new_workspace_owners_until_it_releases() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let child_path = root.join(DELEGATED_DIR).join(LEASE);
    let mut upstream = NodeHolder(
        Command::new("node")
            .args([
                "--input-type=module",
                "-e",
                r#"
import { spawn } from 'node:child_process';
import { acquireDataDirLease } from './electron/data-dir-lease.mjs';
const [path, executable] = process.argv.slice(1);
const owner = acquireDataDirLease(path);
const child = spawn(executable, ['--ignored', '--exact', 'delegated_lease_worker'], {
  env: { ...process.env, ...owner.utilityServerLeaseEnvironment(),
    OMB_LEASE_CRASH_FIXTURE: path, OMB_LEASE_WORKER_MODE: 'hold-orphan' },
  stdio: ['ignore', 'inherit', 'inherit'],
});
const guard = setTimeout(() => child.kill('SIGKILL'), 10000);
child.once('exit', () => clearTimeout(guard));
"#,
            ])
            .arg(root)
            .arg(std::env::current_exe().unwrap())
            .current_dir(test_upstream::root())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut output = BufReader::new(upstream.0.stdout.take().unwrap());
    assert!(
        (&mut output)
            .lines()
            .any(|line| line.unwrap() == "delegated")
    );
    let parent = fs::read(root.join(LEASE)).unwrap();
    let child = fs::read(&child_path).unwrap();

    upstream.0.kill().unwrap();
    upstream.0.wait().unwrap();
    expect_busy(root);
    assert!(node(root, "orphan").status().unwrap().success());
    assert_eq!(fs::read(root.join(LEASE)).unwrap(), parent);
    assert_eq!(fs::read(&child_path).unwrap(), child);

    fs::write(root.join("release-orphan"), []).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while child_path.exists() {
        assert!(Instant::now() < deadline, "orphan did not release");
        thread::sleep(Duration::from_millis(10));
    }
    drop(WorkspaceLease::acquire(root).unwrap());
    assert!(node(root, "free").status().unwrap().success());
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
