use super::{Audit, Journal, folder, journal_sources, month_name};
use crate::workspace::{now_ms, timestamp};
use omb_backend::settings_status::decision_retention_days;
use omb_backend::workspace_lease::WorkspaceLease;
use rustix::fs::{AtFlags, FileType, Mode, OFlags, openat, statat, unlinkat};
use serde_json::Value;
use std::{
    fs::File,
    os::unix::fs::MetadataExt,
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};
use tokio::sync::{Mutex as LeaseMutex, watch};

const DAY_MS: u64 = 86_400_000;
#[cfg(feature = "contract-fixture")]
use std::{sync::Mutex, time::Instant};

#[cfg(feature = "contract-fixture")]
const WRITE_INTERVAL: Duration = Duration::from_secs(3600);
const IDLE_INTERVAL: Duration = Duration::from_secs(6 * 3600);

#[derive(Default)]
#[cfg(feature = "contract-fixture")]
pub(super) struct Schedule {
    last_write_prune: Mutex<[Option<Instant>; 2]>,
}

#[cfg(feature = "contract-fixture")]
impl Schedule {
    pub(super) fn after_write(&self, kind: Journal, now: Instant) -> bool {
        let mut last = self
            .last_write_prune
            .lock()
            .expect("audit retention schedule");
        let stamp = &mut last[match kind {
            Journal::Decisions => 0,
            Journal::Settings => 1,
        }];
        if stamp.is_some_and(|previous| now.duration_since(previous) < WRITE_INTERVAL) {
            return false;
        }
        *stamp = Some(now);
        true
    }
}

impl Audit {
    pub(in crate::workspace) fn start_retention(
        self: &Arc<Self>,
        lease: &Arc<LeaseMutex<WorkspaceLease>>,
        mut stopping: watch::Receiver<()>,
    ) {
        let audit = Arc::downgrade(self);
        let lease = Arc::downgrade(lease);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = stopping.changed() => break,
                    _ = tokio::time::sleep(IDLE_INTERVAL) => (),
                }
                let Some(lease) = lease.upgrade() else { break };
                let Some(audit) = audit.upgrade() else { break };
                let guard = tokio::select! {
                    biased;
                    _ = stopping.changed() => break,
                    guard = lease.lock_owned() => guard,
                };
                let _ = tokio::task::spawn_blocking(move || {
                    if guard.ensure_current().is_ok() {
                        audit.prune_all();
                    }
                })
                .await;
            }
        });
    }

    pub(super) fn prune_all(&self) {
        let Ok(days) = days(&self.workspace) else {
            eprintln!("journal retention skipped: configuration could not be read");
            return;
        };
        if let Ok(now) = now_ms() {
            for kind in [Journal::Decisions, Journal::Settings] {
                self.prune(kind, now, days);
            }
        }
    }

    pub(super) fn prune(&self, kind: Journal, now: u64, days: usize) {
        let Some(cutoff) = now.checked_sub(days as u64 * DAY_MS) else {
            return;
        };
        let Ok(db) = rusqlite::Connection::open_in_memory() else {
            return;
        };
        let Ok(boundary) = timestamp(&db, cutoff) else {
            return;
        };
        prune_months(&self.workspace, kind, &boundary[..7]);
        if matches!(kind, Journal::Decisions) {
            prune_legacy(&self.workspace, cutoff);
        }
    }
}

fn prune_months(workspace: &File, kind: Journal, cutoff_month: &str) {
    let Ok(fd) = openat(workspace, kind.name(), folder::DIR, Mode::empty()) else {
        return;
    };
    let dir = File::from(fd);
    let Ok(names) = journal_sources(Some(&dir), kind) else {
        return;
    };
    for name in names {
        if month_name(&name)
            && &name[..7] < cutoff_month
            && ("01"..="12").contains(&&name[5..7])
            && statat(&dir, name.as_str(), AtFlags::SYMLINK_NOFOLLOW).is_ok_and(|stat| {
                FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile && stat.st_nlink == 1
            })
        {
            let _ = unlinkat(&dir, name.as_str(), AtFlags::empty());
        }
    }
}

fn prune_legacy(workspace: &File, cutoff: u64) {
    let cutoff = UNIX_EPOCH + Duration::from_millis(cutoff);
    for name in ["decisions.ndjson.1", "decisions.ndjson"] {
        let Ok(fd) = openat(
            workspace,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) else {
            continue;
        };
        if File::from(fd).metadata().is_ok_and(|info| {
            info.is_file()
                && info.nlink() == 1
                && info.modified().is_ok_and(|modified| modified <= cutoff)
        }) {
            let _ = unlinkat(workspace, name, AtFlags::empty());
        }
    }
}

pub(super) fn days(workspace: &File) -> std::io::Result<usize> {
    let operator = std::env::var("OMB_DECISION_RETENTION_DAYS").ok();
    let mut read = Ok(None);
    let days = decision_retention_days(operator.as_deref(), || {
        read = match folder::read(workspace, "config.json", 1024 * 1024) {
            Ok(bytes) => serde_json::from_slice::<Value>(
                bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes),
            )
            .map(|config| config["decisions"]["retentionDays"].as_f64())
            .map_err(std::io::Error::from),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        };
        read.as_ref().ok().copied().flatten()
    });
    read.map(|_| days as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Instant;

    #[test]
    fn keeps_a_month_until_its_end_at_the_utc_cutoff() {
        let root = tempfile::tempdir().unwrap();
        let lease = WorkspaceLease::acquire(root.path()).unwrap();
        let audit = Audit::open(&lease).unwrap();
        let dir = root.path().join("decisions");
        fs::create_dir(&dir).unwrap();
        let january = dir.join("2026-01.ndjson");
        let february = dir.join("2026-02.ndjson");
        fs::write(&january, b"January").unwrap();
        fs::write(&february, b"February").unwrap();
        let db = rusqlite::Connection::open_in_memory().unwrap();
        let march_three: u64 = db
            .query_row(
                "SELECT CAST(strftime('%s', '2026-03-03') AS INTEGER) * 1000",
                [],
                |row| row.get(0),
            )
            .unwrap();
        audit.prune(Journal::Decisions, march_three - 1, 30);
        assert!(january.exists());
        audit.prune(Journal::Decisions, march_three, 30);
        assert!(!january.exists());
        assert!(february.exists());
    }

    #[test]
    #[cfg(feature = "contract-fixture")]
    fn a_successful_write_throttles_only_its_own_journal() {
        let schedule = Schedule::default();
        let start = Instant::now();
        assert!(schedule.after_write(Journal::Decisions, start));
        assert!(!schedule.after_write(
            Journal::Decisions,
            start + WRITE_INTERVAL - Duration::from_millis(1)
        ));
        assert!(schedule.after_write(
            Journal::Settings,
            start + WRITE_INTERVAL - Duration::from_millis(1)
        ));
        assert!(schedule.after_write(Journal::Decisions, start + WRITE_INTERVAL));
    }

    #[tokio::test(start_paused = true)]
    async fn idle_retention_uses_the_workspace_lease() {
        let root = tempfile::tempdir().unwrap();
        let lease = WorkspaceLease::acquire(root.path()).unwrap();
        let audit = Arc::new(Audit::open(&lease).unwrap());
        let lease = Arc::new(LeaseMutex::new(lease));
        let (stop, stopping) = watch::channel(());
        let dir = root.path().join("admin-activity");
        fs::create_dir(&dir).unwrap();
        let expired = dir.join("1999-01.ndjson");
        fs::write(&expired, b"old").unwrap();
        let guard = lease.lock().await;
        audit.start_retention(&lease, stopping);
        tokio::task::yield_now().await;
        tokio::time::advance(IDLE_INTERVAL).await;
        tokio::task::yield_now().await;
        assert!(expired.exists());
        drop(guard);
        let deadline = Instant::now() + Duration::from_secs(3);
        while expired.exists() {
            assert!(Instant::now() < deadline, "idle pruning did not run");
            tokio::task::yield_now().await;
        }
        stop.send(()).unwrap();
    }
}
