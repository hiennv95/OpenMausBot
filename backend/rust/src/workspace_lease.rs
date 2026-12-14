use rustix::fs::{Mode, OFlags};
use rustix::io::Errno;
use rustix::process::{Pid, test_kill_process};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::OnceLock;
use std::time::SystemTime;
use tempfile::NamedTempFile;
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
            && Uuid::parse_str(&self.token).is_ok_and(|id| {
                id.get_version_num() == 4
                    && id.get_variant() == uuid::Variant::RFC4122
                    && id.to_string() == self.token
            })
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
        match test_kill_process(pid) {
            Err(Errno::SRCH) => Ok(()),
            Ok(()) | Err(Errno::PERM) => {
                if cfg!(target_os = "linux")
                    && matches!((self.start, process_start(self.pid as u32)), (Some(old), Some(now)) if old != now)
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

fn boot_session() -> Option<String> {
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

/// Exclusive standalone ownership of an existing workspace, using the Node lease format.
pub struct WorkspaceLease {
    directory: PathBuf,
    record: Vec<u8>,
}

impl WorkspaceLease {
    pub fn acquire(directory: &Path) -> io::Result<Self> {
        let directory = directory.canonicalize()?;
        check_delegated(&directory)?;
        let local = Record::current()?;
        let (candidate, record) = prepare_record(&directory, &local)?;
        let path = directory.join(LEASE);
        loop {
            check_delegated(&directory)?;
            match fs::hard_link(candidate.path(), &path) {
                Ok(()) => {
                    let lease = Self { directory, record };
                    check_delegated(&lease.directory)?;
                    return Ok(lease);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    retire_dead_owner(&directory, &path, &local)?;
                }
                Err(error) => return Err(error),
            }
        }
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    fn release_owned(&self) -> io::Result<()> {
        let path = self.directory.join(LEASE);
        if read_record_bytes(&path)?.as_ref() != Some(&self.record) {
            return Err(io::Error::other("workspace lease owner changed"));
        }
        fs::remove_file(path)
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

fn check_delegated(directory: &Path) -> io::Result<()> {
    match fs::symlink_metadata(directory.join(DELEGATED).join(LEASE)) {
        Ok(_) => Err(busy("workspace has a delegated server lease")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn read_record_bytes(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let invalid = || busy("workspace lease record is invalid");
    let fd = match rustix::fs::open(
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

fn read_record(path: &Path, target: Option<&str>) -> io::Result<Option<(Record, Vec<u8>)>> {
    let Some(bytes) = read_record_bytes(path)? else {
        return Ok(None);
    };
    let record: Record =
        serde_json::from_slice(&bytes).map_err(|_| busy("workspace lease record is invalid"))?;
    if !record.valid() || record.target_token.as_deref() != target {
        return Err(busy("workspace lease record is invalid"));
    }
    Ok(Some((record, bytes)))
}

fn prepare_record(directory: &Path, record: &Record) -> io::Result<(NamedTempFile, Vec<u8>)> {
    let mut bytes = serde_json::to_vec(record)?;
    bytes.push(b'\n');
    let mut candidate = NamedTempFile::new_in(directory)?;
    candidate.write_all(&bytes)?;
    candidate.as_file().sync_all()?;
    Ok((candidate, bytes))
}

fn retire_dead_owner(directory: &Path, lease_path: &Path, local: &Record) -> io::Result<()> {
    let Some((stale, snapshot)) = read_record(lease_path, None)? else {
        return Ok(());
    };
    stale.prove_dead(local)?;
    claim_reaper(directory, local, &stale.token)?;
    check_delegated(directory)?;
    if read_record_bytes(lease_path)?.as_ref() == Some(&snapshot) {
        stale.prove_dead(local)?;
        match fs::remove_file(lease_path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn claim_reaper(directory: &Path, local: &Record, target: &str) -> io::Result<()> {
    let mut reaper = local.clone();
    reaper.token = Uuid::new_v4().to_string();
    reaper.target_token = Some(target.to_owned());
    let (candidate, _) = prepare_record(directory, &reaper)?;
    let mut path = directory.join(format!("{LEASE}.reap-{target}"));
    // These immutable election records and successor names also arbitrate Node contenders.
    for _ in 0..MAX_REAPER_GENERATIONS {
        match fs::hard_link(candidate.path(), &path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if let Some((owner, _)) = read_record(&path, Some(target))? {
                    owner.prove_dead(local)?;
                    let digest = hash_prefix(&owner.token);
                    path = directory.join(format!("{LEASE}.reap-{target}-{digest}"));
                }
            }
            Err(error) => return Err(error),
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
    fn record_bytes_reject_directories_and_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        fs::create_dir(&sub).unwrap();
        assert!(read_record_bytes(&sub).is_err());
        assert_eq!(
            read_record_bytes(&dir.path().join("missing")).unwrap(),
            None
        );

        let target = dir.path().join("target");
        fs::write(&target, "{}").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(read_record_bytes(&link).is_err());
    }
}
