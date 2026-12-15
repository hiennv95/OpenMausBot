use super::provider_settings::has_native_codex;
use omb_backend::engine::{codex_catalog, startup_catalog};
use omb_backend::workspace_lease::WorkspaceLease;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::process::Command;
use tokio::sync::{Mutex, watch};

const CODEX_READ_DEADLINE: Duration = Duration::from_secs(8);

#[derive(PartialEq, Eq)]
struct ExecutableIdentity {
    device: u64,
    inode: u64,
    mtime: i64,
    mtime_ns: i64,
    ctime: i64,
    ctime_ns: i64,
    size: u64,
}

impl ExecutableIdentity {
    fn read(path: &Path) -> Option<Self> {
        let metadata = path.symlink_metadata().ok()?;
        (metadata.is_file() && metadata.mode() & 0o111 != 0).then(|| Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            mtime: metadata.mtime(),
            mtime_ns: metadata.mtime_nsec(),
            ctime: metadata.ctime(),
            ctime_ns: metadata.ctime_nsec(),
            size: metadata.len(),
        })
    }

    fn stamp(&self) -> String {
        format!(
            "{}:{}:{}:{}:{}:{}:{}:{}:{}",
            env!("CARGO_PKG_VERSION"),
            crate::environment::version_for(std::env::var("OMB_APP_VERSION").ok().as_deref()),
            self.device,
            self.inode,
            self.mtime,
            self.mtime_ns,
            self.ctime,
            self.ctime_ns,
            self.size,
        )
    }
}

fn host_path(workspace: &Path) -> Option<OsString> {
    let raw_path = std::env::var_os("PATH")?;
    let host_directories = std::env::split_paths(&raw_path)
        .filter(|directory| directory.is_absolute())
        .filter_map(|directory| directory.canonicalize().ok())
        .filter(|directory| !directory.starts_with(workspace));
    std::env::join_paths(host_directories).ok()
}

fn executable(path: &OsStr, workspace: &Path) -> Option<(PathBuf, ExecutableIdentity)> {
    std::env::split_paths(path)
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join("codex"))
        .find_map(|candidate| {
            let target = candidate.canonicalize().ok()?;
            if target.starts_with(workspace) {
                return None;
            }
            let identity = ExecutableIdentity::read(&target)?;
            Some((target, identity))
        })
}

pub(super) fn official_catalog(
    root: &File,
    workspace: &Path,
) -> Option<startup_catalog::ModelCatalog> {
    let cached = startup_catalog::read_official_codex(root).ok()??;
    let (_, identity) = executable(&host_path(workspace)?, workspace)?;
    (cached.build.as_deref() == Some(identity.stamp().as_str())).then_some(cached.catalog)
}

fn unix_ms() -> Option<f64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_secs_f64() * 1000.0)
}

pub(crate) async fn refresh(
    lease: Arc<Mutex<WorkspaceLease>>,
    mut stopping: watch::Receiver<()>,
    workspace_events: Option<Arc<super::Workspace>>,
) {
    let (path, workspace, probe) = {
        let held = tokio::select! {
            biased;
            _ = stopping.changed() => return,
            lease = lease.lock() => lease,
        };
        let Ok(root) = held.ensure_current().and_then(|()| held.open_root()) else {
            return;
        };
        if !has_native_codex(&root) {
            return;
        }
        let Some(path) = host_path(held.directory()) else {
            return;
        };
        let workspace = held.directory().to_owned();
        let Some(probe) = executable(&path, &workspace) else {
            return;
        };
        (path, workspace, probe)
    };
    let (cli, identity) = &probe;
    let same_executable = || executable(&path, &workspace).as_ref() == Some(&probe);
    let stamp = identity.stamp();
    let Some(observed_at) = unix_ms() else {
        return;
    };
    {
        let held = tokio::select! {
            biased;
            _ = stopping.changed() => return,
            lease = lease.lock() => lease,
        };
        let Ok(root) = held.ensure_current().and_then(|()| held.open_root()) else {
            return;
        };
        match startup_catalog::read_official_codex(&root) {
            Ok(Some(entry)) if entry.fresh(observed_at, &stamp, false, None) => return,
            Err(_) => return,
            _ => {}
        }
    }
    let Ok(home) = tempfile::tempdir() else {
        return;
    };
    for _ in 0..2 {
        let mut command = Command::new(cli);
        command
            .env_clear()
            .env("PATH", &path)
            .env("HOME", home.path())
            .env("CODEX_HOME", home.path())
            .env("TMPDIR", home.path())
            .current_dir(home.path())
            .args([
                "app-server",
                "-c",
                "model_provider=\"openai\"",
                "-c",
                "analytics.enabled=false",
                "-c",
                "feedback.enabled=false",
                "-c",
                "check_for_update_on_startup=false",
            ]);

        if stopping.has_changed().unwrap_or(true) {
            return;
        }
        if !same_executable() {
            eprintln!("Codex official model cache refresh skipped after Codex executable changed");
            return;
        }
        let fetched = codex_catalog::read_until(&mut command, CODEX_READ_DEADLINE, async {
            let _ = stopping.changed().await;
        })
        .await;
        if fetched
            .as_ref()
            .is_err_and(|error| error.kind() == std::io::ErrorKind::Interrupted)
        {
            return;
        }
        if let Ok(Some(catalog)) = fetched {
            let held = tokio::select! {
                biased;
                _ = stopping.changed() => return,
                lease = lease.lock() => lease,
            };
            let Ok(root) = held.ensure_current().and_then(|()| held.open_root()) else {
                eprintln!(
                    "Codex official model cache refresh discarded after workspace lease changed"
                );
                return;
            };
            if !has_native_codex(&root) {
                return;
            }
            match startup_catalog::write_official_codex(
                &root,
                &catalog,
                observed_at,
                &stamp,
                same_executable,
            ) {
                Ok(true) => {
                    if let Some(workspace) = &workspace_events {
                        workspace.publish_provider_refresh(&root);
                    }
                }
                Ok(false) => eprintln!(
                    "Codex official model cache refresh discarded after Codex executable changed"
                ),
                Err(error) => eprintln!(
                    "Codex official model cache refresh could not be saved ({:?})",
                    error.kind()
                ),
            }
            return;
        }
    }
}
