use rustix::fs::{AtFlags, CWD, Mode, OFlags, fstat, linkat, mkdirat, openat, unlinkat};
use rustix::io::Errno;
use rustix::process::{Pid, getppid, test_kill_process};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
#[cfg(any(target_os = "linux", test))]
use std::fs;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::OnceLock;
use std::time::SystemTime;
use uuid::Uuid;

const LEASE: &str = "openmausbot-server.lease";
const DELEGATED: &str = ".openmausbot-server-child";
const MAX_RECORD: u64 = 4096;
const MAX_REAPER_GENERATIONS: usize = 128;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    version: u8,
    pid: i32,
    host: String,
    token: String,
    created_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    boot: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ns: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    start: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    machine: Option<String>,
    #[serde(
        default,
        deserialize_with = "read_uptime",
        skip_serializing_if = "Option::is_none"
    )]
    uptime: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_token: Option<String>,
}

impl Record {
    fn current() -> io::Result<Self> {
        static HOST: OnceLock<(Option<String>, Option<String>)> = OnceLock::new();
        let host = rustix::system::uname()
            .nodename()
            .to_str()
            .map_err(io::Error::other)?
            .to_owned();
        let (boot, machine) = HOST.get_or_init(|| (boot_session(), machine_id()));
        let created_at = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_millis();
        let record = Self {
            version: 1,
            pid: i32::try_from(process::id()).map_err(io::Error::other)?,
            host,
            token: Uuid::new_v4().to_string(),
            created_at: u64::try_from(created_at).map_err(io::Error::other)?,
            boot: boot.clone(),
            ns: pid_namespace(),
            start: own_process_start(),
            machine: machine.clone(),
            uptime: None,
            target_token: None,
        };
        if !record.valid() {
            return Err(io::Error::other("invalid workspace owner identity"));
        }
        Ok(record)
    }

    fn valid(&self) -> bool {
        self.version == 1
            && self.pid > 0
            && !self.host.is_empty()
            && self.host.encode_utf16().count() <= 255
            && !self.host.contains(['\r', '\n', '\0'])
            && valid_token(&self.token)
            && (1..(1 << 53)).contains(&self.created_at)
            && self.boot.as_deref().is_none_or(valid_boot_id)
            && self.ns.as_deref().is_none_or(valid_namespace)
            && self.start.is_none_or(|ticks| ticks < (1 << 53))
            && self.machine.as_deref().is_none_or(|id| {
                id.len() == 32
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
    }

    fn prove_dead(&self, local: &Record) -> io::Result<()> {
        if matches!((&self.machine, &local.machine), (Some(owner), Some(ours)) if owner != ours) {
            return Err(busy("workspace lease belongs to another machine"));
        }
        let same_boot =
            matches!((&self.boot, &local.boot), (Some(owner), Some(ours)) if owner == ours);
        let same_machine = self.machine.is_some() && self.machine == local.machine;
        let earlier_boot = same_machine
            && matches!((&self.boot, &local.boot), (Some(owner), Some(ours)) if owner != ours)
            && (cfg!(target_os = "macos") || self.host == local.host);
        if earlier_boot {
            return Ok(());
        }
        if !same_boot || (cfg!(target_os = "linux") && (self.ns.is_none() || self.ns != local.ns)) {
            return Err(busy(
                "workspace lease identity cannot be verified on this boot",
            ));
        }
        let pid = Pid::from_raw(self.pid).expect("validated positive PID");
        self.pid_verdict(cfg!(target_os = "linux"), test_kill_process(pid), || {
            process_start(self.pid as u32)
        })
    }

    fn pid_verdict(
        &self,
        linux: bool,
        probe: Result<(), Errno>,
        start_now: impl FnOnce() -> Option<u64>,
    ) -> io::Result<()> {
        match probe {
            Err(Errno::SRCH) => Ok(()),
            Ok(()) | Err(Errno::PERM) => {
                if linux
                    && matches!((self.start, start_now()), (Some(old), Some(now)) if old != now)
                {
                    Ok(())
                } else {
                    Err(busy("workspace lease owner is still active"))
                }
            }
            Err(error) => Err(error.into()),
        }
    }
}

fn valid_token(token: &str) -> bool {
    Uuid::parse_str(token).is_ok_and(|id| {
        id.get_version_num() == 4
            && id.get_variant() == uuid::Variant::RFC4122
            && id.to_string() == token
    })
}

fn read_uptime<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    u64::deserialize(d).map(Some)
}

fn valid_boot_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b":_.-".contains(&byte))
}

fn valid_namespace(id: &str) -> bool {
    (1..=20).contains(&id.len()) && !id.starts_with('0') && id.bytes().all(|b| b.is_ascii_digit())
}

pub(crate) fn boot_session() -> Option<String> {
    #[cfg(target_os = "linux")]
    let raw = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    #[cfg(target_os = "macos")]
    let raw = command_output("/usr/sbin/sysctl", &["-n", "kern.bootsessionuuid"])?;
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let raw = String::new();
    let id = raw.trim();
    valid_boot_id(id).then(|| id.to_owned())
}

fn machine_id() -> Option<String> {
    #[cfg(target_os = "macos")]
    let raw = {
        let output = command_output("/usr/sbin/ioreg", &["-rd1", "-c", "IOPlatformExpertDevice"])?;
        let (_, value) = output
            .lines()
            .find_map(|line| line.split_once("\"IOPlatformUUID\""))?;
        let id = value.split('"').nth(1)?;
        Uuid::parse_str(id).ok()?;
        id.to_owned()
    };
    #[cfg(target_os = "linux")]
    let raw = {
        if [
            "/.dockerenv",
            "/run/.containerenv",
            "/run/systemd/container",
        ]
        .iter()
        .any(|path| Path::new(path).exists())
            || fs::read_to_string("/proc/1/comm").ok()?.trim() != "systemd"
        {
            return None;
        }
        ["/etc/machine-id", "/var/lib/dbus/machine-id"]
            .iter()
            .find_map(|path| {
                let raw = fs::read_to_string(path).ok()?;
                let id = raw.trim();
                (id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())).then(|| id.to_owned())
            })?
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let raw = String::new();
    (!raw.is_empty())
        .then(|| hash_prefix(&format!("openmausbot-machine:{}", raw.to_ascii_lowercase())))
}

#[cfg(target_os = "macos")]
fn command_output(path: &str, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new(path).args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8(output.stdout).ok())
        .flatten()
}

fn pid_namespace() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let path = fs::read_link("/proc/self/ns/pid").ok()?;
        let id = path.to_str()?.strip_prefix("pid:[")?.strip_suffix(']')?;
        valid_namespace(id).then(|| id.to_owned())
    }
    #[cfg(not(target_os = "linux"))]
    None
}

#[cfg(target_os = "linux")]
fn own_process_start() -> Option<u64> {
    start_ticks(Path::new("/proc/self/stat"))
}

#[cfg(not(target_os = "linux"))]
fn own_process_start() -> Option<u64> {
    None
}

fn process_start(_pid: u32) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let namespace = fs::read_link(format!("/proc/{_pid}/ns/pid")).ok()?;
        if namespace != fs::read_link("/proc/self/ns/pid").ok()? {
            return None;
        }
        start_ticks(Path::new(&format!("/proc/{_pid}/stat")))
    }
    #[cfg(not(target_os = "linux"))]
    None
}

#[cfg(target_os = "linux")]
fn start_ticks(path: &Path) -> Option<u64> {
    let stat = fs::read_to_string(path).ok()?;
    let ticks = stat
        .rsplit_once(')')?
        .1
        .split_ascii_whitespace()
        .nth(19)?
        .parse()
        .ok()?;
    (ticks < (1 << 53)).then_some(ticks)
}

fn hash_prefix(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))[..32].to_owned()
}

/// Exclusive ownership of an existing workspace, using the Node lease format.
pub struct WorkspaceLease {
    directory: PathBuf,
    given: PathBuf,
    slot: OwnedFd,
    delegated_root: Option<OwnedFd>,
    record: Vec<u8>,
}

impl WorkspaceLease {
    pub fn acquire(directory: &Path) -> io::Result<Self> {
        let given = std::path::absolute(directory)?;
        let directory = directory.canonicalize()?;
        let root = open_directory(CWD, &directory)?;
        let local = Record::current()?;
        Self::claim(directory, given, root, &local, |directory, root| {
            check_directory(CWD, directory, root)?;
            check_delegated(root, &local)
        })
    }

    /// Claim a subordinate slot from the live desktop process that launched this child.
    pub fn acquire_delegated(directory: &Path, capability: &str) -> io::Result<Self> {
        let (pid, token) = parse_delegation(capability)?;
        let given = std::path::absolute(directory)?;
        let directory = directory.canonicalize()?;
        let root = open_directory(CWD, &directory)?;
        let local = Record::current()?;
        validate_parent(&root, &local, pid, token)?;
        match mkdirat(&root, DELEGATED, Mode::RWXU) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(error) => return Err(error.into()),
        }
        let slot = open_directory(&root, DELEGATED)?;
        let mut lease = Self::claim(directory, given, slot, &local, |directory, slot| {
            #[cfg(test)]
            crash::step();
            check_directory(CWD, directory, &root)?;
            check_directory(&root, DELEGATED, slot)?;
            validate_parent(&root, &local, pid, token)
        })?;
        lease.delegated_root = Some(root);
        Ok(lease)
    }

    fn claim(
        directory: PathBuf,
        given: PathBuf,
        slot: OwnedFd,
        local: &Record,
        check: impl Fn(&Path, &OwnedFd) -> io::Result<()>,
    ) -> io::Result<Self> {
        check(&directory, &slot)?;
        let (candidate, record) = prepare_record(&slot, local)?;
        loop {
            check(&directory, &slot)?;
            match linkat(
                &slot,
                candidate.name.as_str(),
                &slot,
                LEASE,
                AtFlags::empty(),
            ) {
                Ok(()) => {
                    drop(candidate);
                    let lease = Self {
                        directory,
                        given,
                        slot,
                        delegated_root: None,
                        record,
                    };
                    check(&lease.directory, &lease.slot)?;
                    return Ok(lease);
                }
                Err(Errno::EXIST) => {
                    retire_dead_owner(&slot, local, || check(&directory, &slot))?;
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// The workspace path as configured, before symlink resolution; Node persists paths in this form.
    pub fn configured_directory(&self) -> &Path {
        &self.given
    }

    /// Open the directory inode covered by this lease, including a delegated lease.
    pub fn open_root(&self) -> io::Result<File> {
        Ok(File::from(open_directory(
            self.delegated_root.as_ref().unwrap_or(&self.slot),
            ".",
        )?))
    }

    /// Verify that the lease still owns its original slot before performing background writes.
    pub fn ensure_current(&self) -> io::Result<()> {
        let root = self.delegated_root.as_ref().unwrap_or(&self.slot);
        check_directory(CWD, &self.directory, root)?;
        if self.delegated_root.is_some() {
            check_directory(root, DELEGATED, &self.slot)?;
        }
        if read_record_bytes(&self.slot, LEASE)?.as_ref() != Some(&self.record) {
            return Err(io::Error::other("workspace lease owner changed"));
        }
        Ok(())
    }

    fn release_owned(&self) -> io::Result<()> {
        if read_record_bytes(&self.slot, LEASE)?.as_ref() != Some(&self.record) {
            return Err(io::Error::other("workspace lease owner changed"));
        }
        Ok(unlinkat(&self.slot, LEASE, AtFlags::empty())?)
    }
}

impl Drop for WorkspaceLease {
    fn drop(&mut self) {
        if let Err(error) = self.release_owned() {
            eprintln!("workspace lease release failed: {error}");
        }
    }
}

fn busy(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::AlreadyExists, message)
}

fn invalid_delegation() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "invalid desktop workspace lease delegation",
    )
}

fn parse_delegation(capability: &str) -> io::Result<(i32, &str)> {
    let (pid, token) = capability
        .strip_prefix("v1:")
        .and_then(|value| value.split_once(':'))
        .ok_or_else(invalid_delegation)?;
    if pid.starts_with('0') || !pid.bytes().all(|byte| byte.is_ascii_digit()) || !valid_token(token)
    {
        return Err(invalid_delegation());
    }
    let pid = pid.parse::<i32>().map_err(|_| invalid_delegation())?;
    Ok((pid, token))
}

fn validate_parent(root: &OwnedFd, local: &Record, pid: i32, token: &str) -> io::Result<()> {
    if Pid::as_raw(getppid()) != pid {
        return Err(invalid_delegation());
    }
    let Some((owner, _)) = read_record(root, LEASE, None)? else {
        return Err(invalid_delegation());
    };
    let boot_conflict =
        matches!((&owner.boot, &local.boot), (Some(parent), Some(ours)) if parent != ours);
    let same_boot = owner.boot.is_some() && owner.boot == local.boot;
    let machine_conflict =
        matches!((&owner.machine, &local.machine), (Some(parent), Some(ours)) if parent != ours);
    let same_mac =
        cfg!(target_os = "macos") && owner.machine.is_some() && owner.machine == local.machine;
    if owner.pid != pid
        || owner.token != token
        || machine_conflict
        || boot_conflict
        || !(same_boot || same_mac || owner.host == local.host)
        || (cfg!(target_os = "linux") && (owner.ns.is_none() || owner.ns != local.ns))
        || (cfg!(target_os = "linux")
            && owner.start.is_some()
            && owner.start != process_start(pid as u32))
        || Pid::as_raw(getppid()) != pid
    {
        return Err(invalid_delegation());
    }
    Ok(())
}

fn open_directory(parent: impl AsFd, path: impl rustix::path::Arg) -> rustix::io::Result<OwnedFd> {
    openat(
        parent,
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )
}

fn check_directory(
    parent: impl AsFd,
    path: impl rustix::path::Arg,
    directory: &OwnedFd,
) -> io::Result<()> {
    let expected = fstat(directory)?;
    let current = fstat(open_directory(parent, path)?)?;
    if (expected.st_dev, expected.st_ino) != (current.st_dev, current.st_ino) {
        return Err(busy("workspace lease directory changed"));
    }
    Ok(())
}

fn check_delegated(root: &OwnedFd, local: &Record) -> io::Result<()> {
    let child = match open_directory(root, DELEGATED) {
        Ok(child) => child,
        Err(Errno::NOENT) => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if let Some((owner, _)) = read_record(&child, LEASE, None)? {
        owner.prove_dead(local)?;
    }
    Ok(())
}

fn read_record_bytes(
    directory: impl AsFd,
    path: impl rustix::path::Arg,
) -> io::Result<Option<Vec<u8>>> {
    let invalid = || busy("workspace lease record is invalid");
    let fd = match openat(
        directory,
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(None),
        Err(Errno::LOOP) => return Err(invalid()),
        Err(error) => return Err(error.into()),
    };
    let file = File::from(fd);
    if !file.metadata()?.is_file() {
        return Err(invalid());
    }
    let mut bytes = Vec::new();
    file.take(MAX_RECORD + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_RECORD {
        return Err(invalid());
    }
    Ok(Some(bytes))
}

fn read_record(
    directory: &OwnedFd,
    path: &str,
    target: Option<&str>,
) -> io::Result<Option<(Record, Vec<u8>)>> {
    let Some(bytes) = read_record_bytes(directory, path)? else {
        return Ok(None);
    };
    let record: Record =
        serde_json::from_slice(&bytes).map_err(|_| busy("workspace lease record is invalid"))?;
    if !record.valid() || record.target_token.as_deref() != target {
        return Err(busy("workspace lease record is invalid"));
    }
    Ok(Some((record, bytes)))
}

struct Candidate<'a> {
    slot: &'a OwnedFd,
    name: String,
}

impl Drop for Candidate<'_> {
    fn drop(&mut self) {
        let _ = unlinkat(self.slot, self.name.as_str(), AtFlags::empty());
    }
}

fn prepare_record<'a>(slot: &'a OwnedFd, record: &Record) -> io::Result<(Candidate<'a>, Vec<u8>)> {
    let mut bytes = serde_json::to_vec(record)?;
    bytes.push(b'\n');
    let name = format!("{LEASE}.candidate-{}-{}", record.pid, record.token);
    let fd = openat(
        slot,
        name.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?;
    let candidate = Candidate { slot, name };
    let mut file = File::from(fd);
    file.write_all(&bytes)?;
    file.sync_all()?;
    Ok((candidate, bytes))
}

fn retire_dead_owner(
    directory: &OwnedFd,
    local: &Record,
    check: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let Some((stale, snapshot)) = read_record(directory, LEASE, None)? else {
        return Ok(());
    };
    stale.prove_dead(local)?;
    claim_reaper(directory, local, &stale.token)?;
    check()?;
    if read_record_bytes(directory, LEASE)?.as_ref() == Some(&snapshot) {
        stale.prove_dead(local)?;
        match unlinkat(directory, LEASE, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn claim_reaper(directory: &OwnedFd, local: &Record, target: &str) -> io::Result<()> {
    let mut reaper = local.clone();
    reaper.token = Uuid::new_v4().to_string();
    reaper.target_token = Some(target.to_owned());
    let (candidate, _) = prepare_record(directory, &reaper)?;
    let mut name = format!("{LEASE}.reap-{target}");
    // These immutable election records and successor names also arbitrate Node contenders.
    for _ in 0..MAX_REAPER_GENERATIONS {
        match linkat(
            directory,
            candidate.name.as_str(),
            directory,
            name.as_str(),
            AtFlags::empty(),
        ) {
            Ok(()) => return Ok(()),
            Err(Errno::EXIST) => {
                if let Some((owner, _)) = read_record(directory, &name, Some(target))? {
                    owner.prove_dead(local)?;
                    let digest = hash_prefix(&owner.token);
                    name = format!("{LEASE}.reap-{target}-{digest}");
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    Err(busy(
        "workspace lease recovery exceeded the generation limit",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> Record {
        Record::current().unwrap()
    }

    #[test]
    fn a_claim_that_fails_its_post_link_check_removes_its_own_record() {
        let dir = tempfile::tempdir().unwrap();
        let directory = dir.path().canonicalize().unwrap();
        let slot = open_directory(CWD, &directory).unwrap();
        let checks = std::cell::Cell::new(0);
        let refused = WorkspaceLease::claim(
            directory.clone(),
            directory.clone(),
            slot,
            &record(),
            |_, _| {
                checks.set(checks.get() + 1);
                if checks.get() == 3 {
                    Err(busy("a delegated child appeared while linking"))
                } else {
                    Ok(())
                }
            },
        );
        assert_eq!(checks.get(), 3, "the third check runs after the link");
        assert_eq!(refused.err().unwrap().kind(), io::ErrorKind::AlreadyExists);
        assert!(!directory.join(LEASE).exists());
        let lease = WorkspaceLease::acquire(&directory).unwrap();
        assert!(directory.join(LEASE).exists());
        drop(lease);
        assert!(!directory.join(LEASE).exists());
    }

    fn exited_pid() -> i32 {
        let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        child.wait().unwrap();
        child.id() as i32
    }

    fn dead_record(target: Option<&str>) -> Record {
        let mut dead = record();
        dead.pid = exited_pid();
        dead.token = Uuid::new_v4().to_string();
        dead.target_token = target.map(str::to_owned);
        dead
    }

    fn write_record(directory: &Path, name: &str, record: &Record) {
        let mut bytes = serde_json::to_vec(record).unwrap();
        bytes.push(b'\n');
        std::fs::write(directory.join(name), bytes).unwrap();
    }

    fn crashed_reapers(directory: &Path, target: &str, generations: usize) {
        let mut name = format!("{LEASE}.reap-{target}");
        for _ in 0..generations {
            let reaper = dead_record(Some(target));
            write_record(directory, &name, &reaper);
            name = format!("{LEASE}.reap-{target}-{}", hash_prefix(&reaper.token));
        }
    }

    #[test]
    fn recovery_continues_past_a_reaper_that_crashed() {
        let dir = tempfile::tempdir().unwrap();
        let directory = dir.path().canonicalize().unwrap();
        let stale = dead_record(None);
        write_record(&directory, LEASE, &stale);
        crashed_reapers(&directory, &stale.token, 3);
        let lease = WorkspaceLease::acquire(&directory).unwrap();
        let owner: Record =
            serde_json::from_slice(&std::fs::read(directory.join(LEASE)).unwrap()).unwrap();
        assert_eq!(owner.pid, std::process::id() as i32);
        drop(lease);
    }

    #[test]
    fn recovery_waits_for_a_live_reaper() {
        let dir = tempfile::tempdir().unwrap();
        let directory = dir.path().canonicalize().unwrap();
        let stale = dead_record(None);
        write_record(&directory, LEASE, &stale);
        let before = std::fs::read(directory.join(LEASE)).unwrap();
        let mut live = record();
        live.token = Uuid::new_v4().to_string();
        live.target_token = Some(stale.token.clone());
        write_record(&directory, &format!("{LEASE}.reap-{}", stale.token), &live);
        let refused = WorkspaceLease::acquire(&directory).err().unwrap();
        assert!(refused.to_string().contains("still active"), "{refused}");
        assert_eq!(std::fs::read(directory.join(LEASE)).unwrap(), before);
    }

    #[test]
    fn recovery_stops_at_the_generation_limit_without_touching_the_stale_record() {
        let dir = tempfile::tempdir().unwrap();
        let directory = dir.path().canonicalize().unwrap();
        let stale = dead_record(None);
        write_record(&directory, LEASE, &stale);
        let before = std::fs::read(directory.join(LEASE)).unwrap();
        crashed_reapers(&directory, &stale.token, MAX_REAPER_GENERATIONS);
        let refused = WorkspaceLease::acquire(&directory).err().unwrap();
        assert!(
            refused.to_string().contains("generation limit"),
            "{refused}"
        );
        assert_eq!(std::fs::read(directory.join(LEASE)).unwrap(), before);
    }

    #[test]
    fn record_validation_matrix() {
        let base = record();
        assert!(base.valid());

        let mut bad = base.clone();
        bad.version = 2;
        assert!(!bad.valid());

        let mut bad = base.clone();
        bad.pid = 0;
        assert!(!bad.valid());

        let mut bad = base.clone();
        bad.host = "a\nb".to_owned();
        assert!(!bad.valid());

        let mut bad = base.clone();
        bad.token = "not-a-uuid".to_owned();
        assert!(!bad.valid());

        let mut bad = base.clone();
        bad.created_at = 0;
        assert!(!bad.valid());

        let mut bad = base.clone();
        bad.machine = Some("xyz".to_owned());
        assert!(!bad.valid());

        let mut good = base.clone();
        good.machine = Some("0123456789abcdef0123456789abcdef".to_owned());
        assert!(good.valid());

        let mut bad = base.clone();
        bad.boot = Some("bad boot!".to_owned());
        assert!(!bad.valid());

        let mut bad = base.clone();
        bad.ns = Some("0".to_owned());
        assert!(!bad.valid());
    }

    #[test]
    fn identity_helpers_match_their_rules() {
        assert!(valid_boot_id("boot:1.2-3_4"));
        assert!(!valid_boot_id(""));
        assert!(!valid_boot_id("has space"));
        assert!(valid_namespace("4026531836"));
        assert!(!valid_namespace("0123"));
        assert!(!valid_namespace("12a"));
        assert_eq!(hash_prefix("abc"), "ba7816bf8f01cfea414140de5dae2223");
        assert_eq!(hash_prefix("abc").len(), 32);
    }

    #[test]
    fn delegation_requires_canonical_pid_and_token() {
        let token = "f2bba42e-46c3-43c4-9843-9b423b175a6d";
        assert_eq!(
            parse_delegation(&format!("v1:42:{token}")).unwrap(),
            (42, token)
        );
        for pid in ["", "0", "01", "-1", "+1", "2147483648"] {
            assert!(parse_delegation(&format!("v1:{pid}:{token}")).is_err());
        }
        for token in [token.to_uppercase(), format!("{token}:extra")] {
            assert!(parse_delegation(&format!("v1:42:{token}")).is_err());
        }
    }

    #[test]
    fn release_only_unlinks_within_the_original_directory() {
        let fixture = tempfile::tempdir().unwrap();
        let workspace = fixture.path().join("workspace");
        let moved = fixture.path().join("moved");
        fs::create_dir(&workspace).unwrap();
        let lease = WorkspaceLease::acquire(&workspace).unwrap();
        lease.ensure_current().unwrap();
        let record = fs::read(workspace.join(LEASE)).unwrap();
        fs::rename(&workspace, &moved).unwrap();
        fs::create_dir(&workspace).unwrap();
        fs::write(workspace.join(LEASE), &record).unwrap();
        fs::write(moved.join("original"), "leased").unwrap();
        let root = lease.open_root().unwrap();
        assert!(openat(&root, "original", OFlags::RDONLY, Mode::empty()).is_ok());
        assert!(lease.ensure_current().is_err());

        drop(lease);

        assert!(!moved.join(LEASE).exists());
        assert_eq!(fs::read(workspace.join(LEASE)).unwrap(), record);
    }

    #[test]
    fn lease_roundtrip_and_live_owner_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let lease = WorkspaceLease::acquire(dir.path()).unwrap();
        assert_eq!(
            lease.directory(),
            dir.path().canonicalize().unwrap().as_path()
        );
        assert!(dir.path().join(LEASE).is_file());

        let second = WorkspaceLease::acquire(dir.path());
        assert!(second.is_err(), "live owner must refuse a second lease");

        drop(lease);
        assert!(!dir.path().join(LEASE).exists());
        let again = WorkspaceLease::acquire(dir.path()).unwrap();
        drop(again);
    }

    #[test]
    fn delegated_and_invalid_records_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(DELEGATED)).unwrap();
        fs::write(dir.path().join(DELEGATED).join(LEASE), "{}").unwrap();
        assert!(WorkspaceLease::acquire(dir.path()).is_err());
        fs::remove_dir_all(dir.path().join(DELEGATED)).unwrap();

        fs::write(dir.path().join(LEASE), "not json").unwrap();
        assert!(WorkspaceLease::acquire(dir.path()).is_err());
        fs::remove_file(dir.path().join(LEASE)).unwrap();

        let oversized = vec![b'x'; (MAX_RECORD + 1) as usize];
        fs::write(dir.path().join(LEASE), oversized).unwrap();
        assert!(WorkspaceLease::acquire(dir.path()).is_err());
    }

    #[test]
    fn dead_owner_is_retired_and_live_owner_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let local = record();
        let mut stale = local.clone();
        stale.pid = 999_999;
        stale.token = Uuid::new_v4().to_string();
        let mut bytes = serde_json::to_vec(&stale).unwrap();
        bytes.push(b'\n');
        fs::write(dir.path().join(LEASE), &bytes).unwrap();

        let lease = WorkspaceLease::acquire(dir.path()).unwrap();
        drop(lease);

        assert!(stale.prove_dead(&local).is_ok());
        let mut live = local.clone();
        live.token = Uuid::new_v4().to_string();
        assert!(live.prove_dead(&local).is_err());

        let mut other_machine = local.clone();
        other_machine.machine = Some("ffffffffffffffffffffffffffffffff".to_owned());
        if local.machine.is_some() {
            assert!(other_machine.prove_dead(&local).is_err());
        }
    }

    #[test]
    fn concurrent_child_slot_recovery_uses_claim_because_acquire_delegated_requires_a_live_parent_and_leaves_a_single_replacement_owner()
     {
        let dir = tempfile::tempdir().unwrap();
        let directory = dir.path().canonicalize().unwrap();
        std::fs::create_dir(directory.join(DELEGATED)).unwrap();
        let child = directory.join(DELEGATED);
        write_record(&child, LEASE, &dead_record(None));
        let before = std::fs::read(child.join(LEASE)).unwrap();
        let barrier = std::sync::Barrier::new(2);
        let outcomes = std::thread::scope(|s| {
            [0, 1]
                .map(|_| {
                    s.spawn(|| {
                        barrier.wait();
                        let local = record();
                        let root = open_directory(CWD, &directory).unwrap();
                        let slot = open_directory(&root, DELEGATED).unwrap();
                        WorkspaceLease::claim(
                            directory.clone(),
                            directory.clone(),
                            slot,
                            &local,
                            |dir, slot| {
                                check_directory(CWD, dir, &root)?;
                                check_directory(&root, DELEGATED, slot)
                            },
                        )
                        .map(|lease| {
                            let token = lease_token(&lease);
                            std::mem::forget(lease);
                            token
                        })
                        .map_err(|error| error.to_string())
                    })
                })
                .map(|handle| handle.join().unwrap())
                .to_vec()
        });
        assert_eq!(outcomes.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(outcomes.iter().filter(|result| result.is_err()).count(), 1);
        let winner = outcomes.into_iter().find_map(|result| result.ok()).unwrap();
        let after = std::fs::read(child.join(LEASE)).unwrap();
        assert_ne!(after, before);
        let owner: Record = serde_json::from_slice(&after).unwrap();
        assert_eq!(owner.token, winner);
        assert_eq!(owner.pid, std::process::id() as i32);
        let names: Vec<String> = std::fs::read_dir(&child)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.iter().filter(|name| *name == LEASE).count(), 1);
        assert!(
            names.iter().all(|name| !name.contains(".candidate-")),
            "{names:?}"
        );
    }

    #[test]
    fn root_acquisition_refuses_while_a_live_child_slot_record_exists() {
        let dir = tempfile::tempdir().unwrap();
        let directory = dir.path().canonicalize().unwrap();
        std::fs::create_dir(directory.join(DELEGATED)).unwrap();
        let live = record();
        write_record(&directory.join(DELEGATED), LEASE, &live);
        let refused = WorkspaceLease::acquire(&directory).err().unwrap();
        assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists);
        let owner: Record =
            serde_json::from_slice(&std::fs::read(directory.join(DELEGATED).join(LEASE)).unwrap())
                .unwrap();
        assert_eq!(owner.token, live.token);
    }

    fn lease_token(lease: &WorkspaceLease) -> String {
        let owner: Record = serde_json::from_slice(
            &std::fs::read(lease.directory.join(DELEGATED).join(LEASE)).unwrap(),
        )
        .unwrap();
        owner.token
    }

    #[test]
    fn record_bytes_reject_directories_and_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        fs::create_dir(&sub).unwrap();
        assert!(read_record_bytes(CWD, &sub).is_err());
        assert_eq!(
            read_record_bytes(CWD, dir.path().join("missing")).unwrap(),
            None
        );

        let target = dir.path().join("target");
        fs::write(&target, "{}").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(read_record_bytes(CWD, &link).is_err());
    }
}

#[cfg(test)]
#[path = "lease_smt.rs"]
mod smt;

#[cfg(test)]
#[path = "lease_crash.rs"]
mod crash;
