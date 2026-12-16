//! The lease decision functions agree with their SMT encodings on every input of this platform.

use super::*;
use std::process::{Command, Stdio};

const CLAIM: &str = include_str!("../../../verification/formal/smt/lease_claim.smt2");
const DELEGATION: &str = include_str!("../../../verification/formal/smt/lease_delegation.smt2");
const BOOT: [Option<&str>; 3] = [None, Some("boot-a"), Some("boot-b")];
const MACHINE: [Option<&str>; 3] = [
    None,
    Some("0123456789abcdef0123456789abcdef"),
    Some("fedcba9876543210fedcba9876543210"),
];
const NAMESPACE: [Option<&str>; 3] = [None, Some("4026531836"), Some("4026531837")];
const HOST: [&str; 2] = ["host-a", "host-b"];

fn options(value: Option<u64>) -> [Option<u64>; 2] {
    [None, Some(value.unwrap_or(7))]
}

/// Ask z3 whether any row disagrees with the model; every answer must be `unsat`.
fn agree(model: &str, rows: &[String]) {
    let mut script = model.to_owned();
    for row in rows {
        script.push_str(&format!("(push)(assert (not {row}))(check-sat)(pop)\n"));
    }
    let mut z3 = Command::new("z3")
        .arg("-in")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("z3 on PATH");
    let mut stdin = z3.stdin.take().unwrap();
    let writer = std::thread::spawn(move || stdin.write_all(script.as_bytes()).unwrap());
    let output = z3.wait_with_output().unwrap();
    writer.join().unwrap();
    let answers = String::from_utf8(output.stdout).unwrap();
    assert_eq!(answers.lines().count(), rows.len(), "{answers}");
    for (row, answer) in rows.iter().zip(answers.lines()) {
        assert_eq!(answer, "unsat", "model and code disagree on {row}");
    }
}

/// (machine present ×2, equal, boot present ×2, equal) as SMT arguments.
fn identity(owner: &Record, local: &Record) -> String {
    format!(
        "{} {} {} {} {} {}",
        owner.machine.is_some(),
        local.machine.is_some(),
        owner.machine == local.machine,
        owner.boot.is_some(),
        local.boot.is_some(),
        owner.boot == local.boot,
    )
}

fn records() -> Vec<(Record, Record)> {
    let base = Record::current().unwrap();
    let mut pairs = Vec::new();
    for owner_boot in BOOT {
        for local_boot in &BOOT[..2] {
            for owner_machine in MACHINE {
                for local_machine in &MACHINE[..2] {
                    for host in HOST {
                        for owner_ns in NAMESPACE {
                            for local_ns in &NAMESPACE[..2] {
                                let mut owner = base.clone();
                                let mut local = base.clone();
                                owner.boot = owner_boot.map(str::to_owned);
                                local.boot = local_boot.map(str::to_owned);
                                owner.machine = owner_machine.map(str::to_owned);
                                local.machine = local_machine.map(str::to_owned);
                                owner.host = host.to_owned();
                                local.host = HOST[0].to_owned();
                                owner.ns = owner_ns.map(str::to_owned);
                                local.ns = local_ns.map(str::to_owned);
                                pairs.push((owner, local));
                            }
                        }
                    }
                }
            }
        }
    }
    pairs
}

#[test]
#[ignore = "needs z3"]
fn prove_dead_matches_the_smt_model() {
    let mut exited = Command::new("/usr/bin/true").spawn().unwrap();
    exited.wait().unwrap();
    let mut rows = Vec::new();
    for (mut owner, local) in records() {
        for (pid, esrch) in [(exited.id() as i32, true), (process::id() as i32, false)] {
            owner.pid = pid;
            let now = process_start(pid as u32);
            for start in options(now) {
                owner.start = start;
                rows.push(format!(
                    "(= (dead {} {} {} {} {} {} {esrch} {} {} {}) {})",
                    cfg!(target_os = "linux"),
                    identity(&owner, &local),
                    owner.host == local.host,
                    owner.ns.is_some(),
                    local.ns.is_some(),
                    owner.ns == local.ns,
                    start.is_some(),
                    now.is_some(),
                    start == now,
                    owner.prove_dead(&local).is_ok(),
                ));
            }
        }
    }
    agree(CLAIM, &rows);
}

#[test]
#[ignore = "needs z3"]
fn validate_parent_matches_the_smt_model() {
    let workspace = tempfile::tempdir().unwrap();
    let root = open_directory(CWD, workspace.path()).unwrap();
    let parent = Pid::as_raw(getppid());
    let token = Uuid::new_v4().to_string();
    let now = process_start(parent as u32);
    let mut rows = Vec::new();
    for (mut owner, local) in records() {
        for (pid, held) in [(parent, true), (parent + 1, false)] {
            for same_token in [true, false] {
                for start in options(now) {
                    owner.pid = pid;
                    owner.start = start;
                    owner.token = if same_token {
                        token.clone()
                    } else {
                        Uuid::new_v4().to_string()
                    };
                    std::fs::write(
                        workspace.path().join(LEASE),
                        serde_json::to_vec(&owner).unwrap(),
                    )
                    .unwrap();
                    rows.push(format!(
                        "(= (accepted {} true {held} {same_token} {} {} {} {} {} {} {} {}) {})",
                        cfg!(target_os = "linux"),
                        identity(&owner, &local),
                        owner.host == local.host,
                        owner.ns.is_some(),
                        local.ns.is_some(),
                        owner.ns == local.ns,
                        start.is_some(),
                        now.is_some(),
                        start == now,
                        validate_parent(&root, &local, parent, &token).is_ok(),
                    ));
                }
            }
        }
    }
    agree(DELEGATION, &rows);
}
