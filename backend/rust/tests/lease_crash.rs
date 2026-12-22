#![cfg(unix)]
//! Real processes racing the lease: a parent that releases or dies while its child starts, and
//! contenders killed at arbitrary moments while recovering a dead owner's record.

use omb_backend::workspace_lease::WorkspaceLease;
use rustix::process::{Pid, test_kill_process};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const LEASE: &str = "openmausbot-server.lease";
const DELEGATION: &str = "OPENMAUSBOT_INTERNAL_DATA_DIR_LEASE";
const DELEGATED_DIR: &str = ".openmausbot-server-child";
const DIR: &str = "OMB_LEASE_CRASH_FIXTURE";
const MODE: &str = "OMB_LEASE_ACTOR_MODE";
const DELAY: &str = "OMB_LEASE_ACTOR_DELAY_US";

fn until(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_micros(200));
    }
}

fn actor(name: &str, directory: &Path, mode: &str, delay_us: u64) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--ignored", "--exact", name])
        .env(DIR, directory)
        .env(MODE, mode)
        .env(DELAY, delay_us.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

struct Spawned(Child);

impl Drop for Spawned {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn alive(pid: i32) -> bool {
    test_kill_process(Pid::from_raw(pid).unwrap()).is_ok()
}

/// Mark that this process holds the workspace, then report any other live holder's marker.
fn hold(directory: &Path, who: &str, body: impl FnOnce()) {
    let mine = directory.join(format!("holder.{who}.{}", std::process::id()));
    fs::write(&mine, "").unwrap();
    for entry in fs::read_dir(directory).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix("holder.") else {
            continue;
        };
        let (other, pid) = rest.split_once('.').unwrap();
        let pid: i32 = pid.parse().unwrap();
        if pid as u32 != std::process::id() && other != who && alive(pid) {
            fs::write(directory.join("violation"), format!("{who} and {name}")).unwrap();
        }
    }
    body();
    fs::remove_file(mine).unwrap();
}

#[test]
#[ignore = "fixture subprocess"]
fn handoff_parent() {
    let directory = std::path::PathBuf::from(std::env::var_os(DIR).unwrap());
    let mode = std::env::var(MODE).unwrap();
    let delay = Duration::from_micros(std::env::var(DELAY).unwrap().parse().unwrap());
    let lease = WorkspaceLease::acquire(&directory).unwrap();
    let record: serde_json::Value =
        serde_json::from_slice(&fs::read(directory.join(LEASE)).unwrap()).unwrap();
    let capability = format!(
        "v1:{}:{}",
        std::process::id(),
        record["token"].as_str().unwrap()
    );
    fs::write(directory.join("parent-ready"), "").unwrap();
    let mut child = actor("handoff_child", &directory, &mode, 0)
        .env(DELEGATION, capability)
        .spawn()
        .unwrap();
    let outcome = directory.join("outcome");
    match mode.as_str() {
        "release-before-start" => drop(lease),
        "release-after-child" => {
            while !outcome.exists() {
                thread::sleep(Duration::from_micros(200));
            }
            drop(lease);
        }
        "release-while-starting" => {
            fs::write(directory.join("gate"), "").unwrap();
            thread::sleep(delay);
            drop(lease);
        }
        "die-while-starting" => {
            fs::write(directory.join("gate"), "").unwrap();
            thread::sleep(delay);
            std::process::exit(0);
        }
        _ => panic!("unknown mode"),
    }
    child.wait().unwrap();
}

#[test]
#[ignore = "fixture subprocess"]
fn handoff_child() {
    let directory = std::path::PathBuf::from(std::env::var_os(DIR).unwrap());
    let mode = std::env::var(MODE).unwrap();
    if mode.ends_with("while-starting") {
        while !directory.join("gate").exists() {
            std::hint::spin_loop();
        }
    } else if mode == "release-before-start" {
        while !alive_root_free(&directory) {
            thread::sleep(Duration::from_micros(200));
        }
    }
    let capability = std::env::var(DELEGATION).unwrap();
    let result = WorkspaceLease::acquire_delegated(&directory, &capability);
    let text = match result {
        Ok(lease) => {
            hold(&directory, "child", || {
                thread::sleep(Duration::from_millis(15))
            });
            drop(lease);
            "held".to_owned()
        }
        Err(error) => format!("{:?}", error.kind()),
    };
    fs::write(directory.join("outcome.tmp"), text).unwrap();
    fs::rename(directory.join("outcome.tmp"), directory.join("outcome")).unwrap();
}

fn alive_root_free(directory: &Path) -> bool {
    !directory.join(LEASE).exists()
}

fn handoff(mode: &str, delay_us: u64) -> String {
    let fixture = tempfile::tempdir().unwrap();
    let directory = fixture.path();
    let parent = Spawned(
        actor("handoff_parent", directory, mode, delay_us)
            .spawn()
            .unwrap(),
    );
    let parent_pid = parent.0.id() as i32;
    until("the parent to hold the lease", || {
        directory.join("parent-ready").exists()
    });
    let finished = std::sync::atomic::AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| {
            while !finished.load(std::sync::atomic::Ordering::Relaxed) {
                if let Ok(lease) = WorkspaceLease::acquire(directory) {
                    hold(directory, "third", || {
                        thread::sleep(Duration::from_millis(1))
                    });
                    drop(lease);
                }
                thread::sleep(Duration::from_micros(100));
            }
        });
        until("the child's outcome", || directory.join("outcome").exists());
        until("the parent to be gone", || {
            !alive(parent_pid) || directory.join("outcome").exists()
        });
        until("the child slot to be vacated", || {
            !directory.join(DELEGATED_DIR).join(LEASE).exists()
        });
        finished.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    drop(parent);
    assert!(
        !directory.join("violation").exists(),
        "{}",
        fs::read_to_string(directory.join("violation")).unwrap_or_default()
    );
    until("the root lease to be free", || {
        WorkspaceLease::acquire(directory).map(drop).is_ok()
    });
    fs::read_to_string(directory.join("outcome")).unwrap()
}

#[test]
fn a_child_started_after_its_parent_released_is_refused() {
    assert_eq!(handoff("release-before-start", 0), "PermissionDenied");
}

#[test]
fn a_child_that_finished_its_start_before_the_parent_released_holds_and_leaves_cleanly() {
    assert_eq!(handoff("release-after-child", 0), "held");
}

#[test]
fn a_parent_that_releases_or_dies_at_any_moment_of_its_childs_start_never_leaves_two_holders() {
    for mode in ["release-while-starting", "die-while-starting"] {
        for delay in (0..40000).step_by(2000) {
            for _ in 0..2 {
                let outcome = handoff(mode, delay);
                let allowed = ["held", "PermissionDenied", "AlreadyExists"];
                assert!(
                    allowed.contains(&outcome.as_str()),
                    "{mode} {delay}: {outcome}"
                );
            }
        }
    }
}

#[test]
#[ignore = "fixture subprocess"]
fn recovering_contender() {
    let directory = std::path::PathBuf::from(std::env::var_os(DIR).unwrap());
    while !directory.join("gate").exists() {
        std::hint::spin_loop();
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match WorkspaceLease::acquire(&directory) {
            Ok(lease) => {
                hold(&directory, &format!("c{}", std::process::id()), || {
                    thread::sleep(Duration::from_millis(3))
                });
                drop(lease);
                return;
            }
            Err(error) => {
                assert_eq!(error.kind(), ErrorKind::AlreadyExists, "{error}");
                assert!(Instant::now() < deadline, "never got the lease");
                thread::sleep(Duration::from_micros(300));
            }
        }
    }
}

fn dead_owner_record() -> Vec<u8> {
    let mut gone = Command::new("/usr/bin/true").spawn().unwrap();
    gone.wait().unwrap();
    let fixture = tempfile::tempdir().unwrap();
    let mut owner = WorkspaceLease::acquire(fixture.path())
        .map(|lease| {
            let bytes = fs::read(fixture.path().join(LEASE)).unwrap();
            drop(lease);
            bytes
        })
        .unwrap();
    let mut value: serde_json::Value = serde_json::from_slice(&owner).unwrap();
    value["pid"] = gone.id().into();
    value["token"] = uuid_like(gone.id()).into();
    owner = serde_json::to_vec(&value).unwrap();
    owner.push(b'\n');
    owner
}

fn uuid_like(seed: u32) -> String {
    format!("{seed:08x}-0000-4000-8000-000000000000")
}

#[test]
fn contenders_killed_at_any_moment_of_recovery_never_leave_two_holders_or_a_dead_directory() {
    let record = dead_owner_record();
    for delay in (0..6000).step_by(250) {
        for victim in 0..3 {
            let fixture = tempfile::tempdir().unwrap();
            let directory = fixture.path();
            fs::write(directory.join(LEASE), &record).unwrap();
            let mut contenders: Vec<Spawned> = (0..3)
                .map(|_| {
                    Spawned(
                        actor("recovering_contender", directory, "", 0)
                            .spawn()
                            .unwrap(),
                    )
                })
                .collect();
            thread::sleep(Duration::from_millis(60));
            fs::write(directory.join("gate"), "").unwrap();
            thread::sleep(Duration::from_micros(delay));
            contenders[victim].0.kill().unwrap();
            contenders[victim].0.wait().unwrap();
            for (index, contender) in contenders.iter_mut().enumerate() {
                let status = contender.0.wait().unwrap();
                assert!(
                    index == victim || status.success(),
                    "delay {delay} victim {victim}: contender {index} {status}"
                );
            }
            assert!(
                !directory.join("violation").exists(),
                "delay {delay} victim {victim}: {}",
                fs::read_to_string(directory.join("violation")).unwrap_or_default()
            );
            drop(WorkspaceLease::acquire(directory).expect("directory usable after the crash"));
        }
    }
}
