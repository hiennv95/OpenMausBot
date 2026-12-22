//! Handoff, crash and PID-reuse points of the workspace lease protocol.

use super::*;
use std::cell::{Cell, RefCell};
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

const KILL_AT: &str = "OMB_LEASE_KILL_AT";
const DIR: &str = "OMB_LEASE_CRASH_DIR";

thread_local! {
    static STEP: RefCell<Option<Box<dyn FnMut()>>> = const { RefCell::new(None) };
}

pub(super) fn step() {
    STEP.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook();
        }
    });
}

struct Process(Child);

impl Process {
    fn live() -> Self {
        Self(
            Command::new("sleep")
                .arg("120")
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }

    fn pid(&self) -> i32 {
        self.0.id() as i32
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn dead_pid() -> i32 {
    let mut child = Command::new("/usr/bin/true").spawn().unwrap();
    child.wait().unwrap();
    child.id() as i32
}

fn owned_by(pid: i32, target: Option<&str>) -> Record {
    let mut owner = Record::current().unwrap();
    owner.pid = pid;
    owner.start = process_start(pid as u32);
    owner.token = Uuid::new_v4().to_string();
    owner.target_token = target.map(str::to_owned);
    owner
}

fn write_record(directory: &Path, name: &str, record: &Record) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(record).unwrap();
    bytes.push(b'\n');
    fs::write(directory.join(name), &bytes).unwrap();
    bytes
}

fn read_owner(directory: &Path, name: &str) -> Record {
    serde_json::from_slice(&fs::read(directory.join(name)).unwrap()).unwrap()
}

fn names(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn workspace() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let directory = dir.path().canonicalize().unwrap();
    (dir, directory)
}

#[test]
#[ignore = "fixture subprocess"]
fn killed_claimant() {
    let directory = PathBuf::from(std::env::var_os(DIR).expect("isolated fixture"));
    let at: usize = std::env::var(KILL_AT).unwrap().parse().unwrap();
    let slot = open_directory(CWD, &directory).unwrap();
    let calls = Cell::new(0);
    let _ = WorkspaceLease::claim(
        directory.clone(),
        directory,
        slot,
        &Record::current().unwrap(),
        |directory, slot| {
            check_directory(CWD, directory, slot)?;
            calls.set(calls.get() + 1);
            if calls.get() == at {
                println!("parked");
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(3600));
                }
            }
            Ok(())
        },
    );
    println!("finished");
}

/// Run a claimant that stalls in its `at`-th check, then SIGKILL it there. Returns its PID.
fn kill_claimant_at(directory: &Path, at: usize) -> i32 {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "--nocapture",
            "workspace_lease::crash::killed_claimant",
        ])
        .env(DIR, directory)
        .env(KILL_AT, at.to_string())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    loop {
        line.clear();
        assert_ne!(output.read_line(&mut line).unwrap(), 0, "worker exited");
        if line.trim().ends_with("parked") {
            break;
        }
        assert!(!line.trim().ends_with("finished"), "check {at} never ran");
    }
    let pid = child.id() as i32;
    child.kill().unwrap();
    child.wait().unwrap();
    pid
}

fn next_starter_recovers(directory: &Path) {
    let lease = WorkspaceLease::acquire(directory).expect("the next starter recovers");
    assert_eq!(read_owner(directory, LEASE).pid, process::id() as i32);
    let second = WorkspaceLease::acquire(directory)
        .err()
        .expect("two holders");
    assert_eq!(second.kind(), io::ErrorKind::AlreadyExists);
    lease.ensure_current().unwrap();
    drop(lease);
    assert!(!directory.join(LEASE).exists());
    drop(WorkspaceLease::acquire(directory).expect("usable after release"));
}

fn killed_in(stale: bool, at: usize) -> (tempfile::TempDir, PathBuf, i32, Option<Record>) {
    let (keep, directory) = workspace();
    let stale = stale.then(|| {
        let record = owned_by(dead_pid(), None);
        write_record(&directory, LEASE, &record);
        record
    });
    let pid = kill_claimant_at(&directory, at);
    (keep, directory, pid, stale)
}

#[test]
fn a_reaper_killed_before_it_prepared_anything_leaves_the_stale_record_alone() {
    let (_keep, directory, _, stale) = killed_in(true, 1);
    assert_eq!(names(&directory), [LEASE]);
    assert_eq!(read_owner(&directory, LEASE).token, stale.unwrap().token);
    next_starter_recovers(&directory);
}

#[test]
fn a_reaper_killed_with_only_its_candidate_written_leaves_the_directory_recoverable() {
    let (_keep, directory, pid, stale) = killed_in(true, 2);
    let leftovers = names(&directory);
    assert_eq!(leftovers.len(), 2, "{leftovers:?}");
    assert!(leftovers[1].starts_with(&format!("{LEASE}.candidate-{pid}-")));
    assert_eq!(read_owner(&directory, LEASE).token, stale.unwrap().token);
    next_starter_recovers(&directory);
}

#[test]
fn a_reaper_killed_after_winning_the_election_does_not_block_the_next_starter() {
    let (_keep, directory, pid, stale) = killed_in(true, 3);
    let stale = stale.unwrap();
    let election = read_owner(&directory, &format!("{LEASE}.reap-{}", stale.token));
    assert_eq!(election.pid, pid);
    assert_eq!(election.target_token.as_deref(), Some(stale.token.as_str()));
    assert_eq!(read_owner(&directory, LEASE).token, stale.token);
    next_starter_recovers(&directory);
}

#[test]
fn a_reaper_killed_after_removing_the_stale_record_leaves_no_lease_to_wait_for() {
    let (_keep, directory, pid, stale) = killed_in(true, 4);
    let stale = stale.unwrap();
    assert!(!directory.join(LEASE).exists());
    assert_eq!(
        read_owner(&directory, &format!("{LEASE}.reap-{}", stale.token)).pid,
        pid
    );
    next_starter_recovers(&directory);
}

#[test]
fn a_new_owner_killed_right_after_taking_over_is_recovered_in_turn() {
    let (_keep, directory, pid, stale) = killed_in(true, 5);
    let owner = read_owner(&directory, LEASE);
    assert_eq!(owner.pid, pid);
    assert_ne!(owner.token, stale.unwrap().token);
    next_starter_recovers(&directory);
}

#[test]
fn an_owner_killed_between_linking_and_its_last_check_is_recovered() {
    let (_keep, directory, pid, _) = killed_in(false, 3);
    assert_eq!(read_owner(&directory, LEASE).pid, pid);
    next_starter_recovers(&directory);
}

#[test]
fn a_candidate_orphaned_by_a_crash_does_not_stop_the_next_starter() {
    let (_keep, directory) = workspace();
    let ghost = owned_by(dead_pid(), None);
    write_record(
        &directory,
        &format!("{LEASE}.candidate-{}-{}", ghost.pid, ghost.token),
        &ghost,
    );
    next_starter_recovers(&directory);
}

#[test]
fn a_reaper_that_is_still_running_keeps_the_stale_record_in_place() {
    let (_keep, directory) = workspace();
    let stale = owned_by(dead_pid(), None);
    let before = write_record(&directory, LEASE, &stale);
    let reaper = Process::live();
    write_record(
        &directory,
        &format!("{LEASE}.reap-{}", stale.token),
        &owned_by(reaper.pid(), Some(&stale.token)),
    );
    let refused = WorkspaceLease::acquire(&directory).err().unwrap();
    assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(directory.join(LEASE)).unwrap(), before);
}

#[test]
fn a_reaper_never_removes_a_lease_that_a_live_owner_linked_after_its_election() {
    let (_keep, directory) = workspace();
    let stale = owned_by(dead_pid(), None);
    write_record(&directory, LEASE, &stale);
    let successor = Process::live();
    let root = open_directory(CWD, &directory).unwrap();
    let replaced = RefCell::new(Vec::new());
    retire_dead_owner(&root, &Record::current().unwrap(), || {
        fs::remove_file(directory.join(LEASE))?;
        *replaced.borrow_mut() = write_record(&directory, LEASE, &owned_by(successor.pid(), None));
        Ok(())
    })
    .unwrap();
    assert_eq!(fs::read(directory.join(LEASE)).unwrap(), *replaced.borrow());
}

fn parent_record(directory: &Path) -> Record {
    let parent = owned_by(getppid().map_or(1, |pid| Pid::as_raw(Some(pid))), None);
    let mut parent = parent;
    parent.start = None;
    write_record(directory, LEASE, &parent);
    parent
}

fn capability(parent: &Record) -> String {
    format!("v1:{}:{}", parent.pid, parent.token)
}

enum Handoff {
    Released,
    TakenOver(Process),
}

fn delegate_with_parent_event(at: Option<usize>, event: Handoff) -> (PathBuf, io::Result<()>) {
    let (keep, directory) = workspace();
    let parent = parent_record(&directory);
    let calls = Cell::new(0);
    let hook_directory = directory.clone();
    let hook = RefCell::new(Some(event));
    STEP.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
            calls.set(calls.get() + 1);
            if Some(calls.get()) != at {
                return;
            }
            let _ = fs::remove_file(hook_directory.join(LEASE));
            if let Some(Handoff::TakenOver(other)) = hook.borrow_mut().take() {
                write_record(&hook_directory, LEASE, &owned_by(other.pid(), None));
                std::mem::forget(other);
            }
        }));
    });
    let outcome = WorkspaceLease::acquire_delegated(&directory, &capability(&parent)).map(drop);
    STEP.with(|slot| *slot.borrow_mut() = None);
    std::mem::forget(keep);
    (directory, outcome)
}

#[test]
fn a_child_whose_parent_stays_is_admitted() {
    let (directory, outcome) = delegate_with_parent_event(None, Handoff::Released);
    outcome.unwrap();
    assert!(!directory.join(DELEGATED).join(LEASE).exists());
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn a_parent_that_releases_while_its_child_is_starting_leaves_no_child_holder() {
    for at in 1..=3 {
        let (directory, outcome) = delegate_with_parent_event(Some(at), Handoff::Released);
        let error = outcome
            .err()
            .unwrap_or_else(|| panic!("check {at}: child admitted"));
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "check {at}");
        let left = names(&directory.join(DELEGATED));
        assert_eq!(left, Vec::<String>::new(), "check {at}");
        drop(WorkspaceLease::acquire(&directory).expect("the root is free again"));
        fs::remove_dir_all(directory).unwrap();
    }
}

#[test]
fn a_parent_replaced_by_a_live_owner_while_its_child_is_starting_stops_the_child() {
    for at in 1..=3 {
        let other = Process::live();
        let pid = other.pid();
        let (directory, outcome) = delegate_with_parent_event(Some(at), Handoff::TakenOver(other));
        let error = outcome
            .err()
            .unwrap_or_else(|| panic!("check {at}: child admitted"));
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "check {at}");
        assert_eq!(names(&directory.join(DELEGATED)), Vec::<String>::new());
        assert_eq!(read_owner(&directory, LEASE).pid, pid, "check {at}");
        let _ = rustix::process::kill_process(
            Pid::from_raw(pid).unwrap(),
            rustix::process::Signal::KILL,
        );
        fs::remove_dir_all(directory).unwrap();
    }
}

fn linux_owner(start: Option<u64>) -> Record {
    let mut owner = owned_by(4242, None);
    owner.start = start;
    owner
}

#[test]
fn a_reused_pid_is_a_dead_owner_on_linux_only_when_the_start_ticks_differ() {
    let alive = Ok(());
    let owner = linux_owner(Some(100));
    assert!(owner.pid_verdict(true, alive, || Some(101)).is_ok());
    assert!(
        owner
            .pid_verdict(true, Err(Errno::PERM), || Some(101))
            .is_ok()
    );
    for now in [Some(100), None] {
        let refused = owner.pid_verdict(true, alive, || now).err().unwrap();
        assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists);
    }
    let unrecorded = linux_owner(None);
    assert!(unrecorded.pid_verdict(true, alive, || Some(101)).is_err());
}

#[test]
fn start_ticks_are_ignored_off_linux_and_not_read_for_an_absent_pid() {
    let owner = linux_owner(Some(100));
    assert!(owner.pid_verdict(false, Ok(()), || Some(101)).is_err());
    assert!(
        owner
            .pid_verdict(true, Err(Errno::SRCH), || panic!(
                "read ticks of an absent pid"
            ))
            .is_ok()
    );
    let other = owner
        .pid_verdict(true, Err(Errno::INVAL), || Some(101))
        .err()
        .unwrap();
    assert_ne!(other.kind(), io::ErrorKind::AlreadyExists);
}

#[test]
fn a_live_unrelated_process_at_the_recorded_pid_keeps_the_lease_busy_where_ticks_are_absent() {
    let (_keep, directory) = workspace();
    let stranger = Process::live();
    let mut owner = owned_by(stranger.pid(), None);
    owner.start = None;
    let before = write_record(&directory, LEASE, &owner);
    let refused = WorkspaceLease::acquire(&directory).err().unwrap();
    assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(directory.join(LEASE)).unwrap(), before);
}

#[test]
fn a_live_process_with_other_start_ticks_loses_the_lease_only_on_linux() {
    let (_keep, directory) = workspace();
    let stranger = Process::live();
    let mut owner = owned_by(stranger.pid(), None);
    owner.start = Some(owner.start.map_or(1, |ticks| ticks + 1));
    let before = write_record(&directory, LEASE, &owner);
    let taken = WorkspaceLease::acquire(&directory);
    if cfg!(target_os = "linux") {
        taken.unwrap();
    } else {
        assert_eq!(taken.err().unwrap().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(directory.join(LEASE)).unwrap(), before);
    }
}
