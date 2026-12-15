use super::provider_settings::{has_native_codex, read_config};
use omb_backend::engine::provider_fleet::{ProviderFleet, ProviderInstance, provider_fleet};
use omb_backend::engine::{codex_catalog, codex_login, startup_catalog};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::{File, Metadata};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::process::Command;
use tokio::sync::{Mutex, watch};

const CODEX_READ_DEADLINE: Duration = Duration::from_secs(8);

#[derive(Default)]
pub(crate) struct CodexLogins(RwLock<HashMap<String, LoginResult>>);

struct LoginResult {
    account: AccountHome,
    stamp: String,
    snapshot: Value,
}

#[derive(PartialEq, Eq)]
struct AccountHome {
    home: PathBuf,
    codex_home: PathBuf,
    device: u64,
    inode: u64,
    auth_file: Option<FileIdentity>,
    config_file: Option<FileIdentity>,
}

impl AccountHome {
    fn select(entry: &ProviderInstance) -> Option<Self> {
        let (home, codex_home) = entry.native_codex_home_overrides();
        let home = home
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))?;
        let codex_home = codex_home
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("CODEX_HOME").map(PathBuf::from))
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| home.join(".codex"));
        if !home.is_absolute() || !codex_home.is_absolute() {
            return None;
        }
        let home = home.canonicalize().ok()?;
        if !home.is_dir() {
            return None;
        }
        let codex_home = codex_home.canonicalize().ok()?;
        let metadata = codex_home.metadata().ok()?;
        let identity = |name| match codex_home.join(name).metadata() {
            Ok(metadata) => Ok(Some(FileIdentity::from(&metadata))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        };
        metadata.is_dir().then_some(Self {
            home,
            device: metadata.dev(),
            inode: metadata.ino(),
            auth_file: identity("auth.json").ok()?,
            config_file: identity("config.toml").ok()?,
            codex_home,
        })
    }
}

impl CodexLogins {
    pub(super) fn project(
        &self,
        fleet: &ProviderFleet,
        workspace: &Path,
        rows: &mut [Map<String, Value>],
    ) {
        let observed = self.0.read().expect("Codex login results");
        if observed.is_empty() {
            return;
        }
        let stamp = host_path(workspace)
            .and_then(|path| executable(&path, workspace))
            .map(|(_, identity)| identity.stamp());
        let eligible: HashMap<_, _> = fleet
            .native_codex_instances()
            .map(|entry| (entry.id.as_str(), entry))
            .collect();
        for row in rows {
            let target = row
                .get("instanceId")
                .and_then(Value::as_str)
                .and_then(|id| Some((observed.get(id)?, eligible.get(id))));
            if let Some((result, entry)) = target {
                let stays_current = stamp.as_deref() == Some(result.stamp.as_str())
                    && entry.and_then(|entry| AccountHome::select(entry)).as_ref()
                        == Some(&result.account);
                if stays_current {
                    row.insert("snapshot".into(), result.snapshot.clone());
                } else if let Some(snapshot) =
                    row.get_mut("snapshot").and_then(Value::as_object_mut)
                {
                    snapshot.remove("authenticated");
                    snapshot.remove("account");
                }
            }
        }
    }
}

pub(crate) async fn refresh_logins(
    lease: Arc<Mutex<WorkspaceLease>>,
    mut stopping: watch::Receiver<()>,
    logins: Arc<CodexLogins>,
) {
    let (workspace, fleet) = {
        let held = tokio::select! {
            biased;
            _ = stopping.changed() => return,
            lease = lease.lock() => lease,
        };
        let Ok(fleet) = held
            .ensure_current()
            .and_then(|()| held.open_root())
            .and_then(|root| read_config(&root))
            .and_then(|bytes| provider_fleet(&bytes).map_err(Into::into))
        else {
            return;
        };
        (held.directory().to_owned(), fleet)
    };
    let accounts: Vec<_> = fleet
        .native_codex_instances()
        .filter_map(|entry| Some((entry.id.clone(), AccountHome::select(entry)?)))
        .collect();
    if accounts.is_empty() {
        return;
    }
    let Some(path) = host_path(&workspace) else {
        return;
    };
    let Some(probe) = executable(&path, &workspace) else {
        return;
    };
    let (cli, identity) = &probe;
    let stamp = identity.stamp();
    let Ok(scratch) = tempfile::tempdir() else {
        return;
    };
    let command = |home: &Path, codex_home: &Path| {
        let mut command = Command::new(cli);
        command
            .env_clear()
            .env("PATH", &path)
            .env("HOME", home)
            .env("CODEX_HOME", codex_home)
            .env("TMPDIR", scratch.path())
            .current_dir(scratch.path());
        command
    };
    if stopping.has_changed().unwrap_or(true) {
        return;
    }
    let Ok(Some(version)) = codex_login::version(
        &mut command(scratch.path(), scratch.path()),
        CODEX_READ_DEADLINE,
        async {
            let _ = stopping.changed().await;
        },
    )
    .await
    else {
        return;
    };
    for (id, account) in accounts {
        if stopping.has_changed().unwrap_or(true)
            || executable(&path, &workspace).as_ref() != Some(&probe)
        {
            return;
        }
        let Ok(login) = codex_login::read(
            command(&account.home, &account.codex_home).args(CODEX_PRIVATE_CONFIG),
            CODEX_READ_DEADLINE,
            async {
                let _ = stopping.changed().await;
            },
        )
        .await
        else {
            continue;
        };
        if login.status == codex_login::Status::Unknown {
            continue;
        }
        let held = tokio::select! {
            biased;
            _ = stopping.changed() => return,
            lease = lease.lock() => lease,
        };
        let Ok(root) = held.ensure_current().and_then(|()| held.open_root()) else {
            return;
        };
        let Ok(current) =
            read_config(&root).and_then(|bytes| provider_fleet(&bytes).map_err(Into::into))
        else {
            return;
        };
        let configured = current
            .native_codex_instances()
            .find(|entry| entry.id == id)
            .and_then(AccountHome::select);
        if configured.as_ref() != Some(&account)
            || executable(&path, &workspace).as_ref() != Some(&probe)
        {
            continue;
        }
        let mut snapshot = json!({
            "state": "available",
            "version": version,
            "authenticated": login.status == codex_login::Status::SignedIn,
            "billing": "subscription",
        });
        if login.api_key {
            snapshot["account"] = json!({"method": "api-key"});
        }
        logins.0.write().expect("Codex login results").insert(
            id,
            LoginResult {
                account,
                stamp: stamp.clone(),
                snapshot,
            },
        );
    }
}

const CODEX_PRIVATE_CONFIG: [&str; 8] = [
    "-c",
    "model_provider=\"openai\"",
    "-c",
    "analytics.enabled=false",
    "-c",
    "feedback.enabled=false",
    "-c",
    "check_for_update_on_startup=false",
];

#[derive(PartialEq, Eq)]
struct FileIdentity {
    device: u64,
    inode: u64,
    mtime: i64,
    mtime_ns: i64,
    ctime: i64,
    ctime_ns: i64,
    size: u64,
}

impl From<&Metadata> for FileIdentity {
    fn from(metadata: &Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            mtime: metadata.mtime(),
            mtime_ns: metadata.mtime_nsec(),
            ctime: metadata.ctime(),
            ctime_ns: metadata.ctime_nsec(),
            size: metadata.len(),
        }
    }
}

impl FileIdentity {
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

fn executable(path: &OsStr, workspace: &Path) -> Option<(PathBuf, FileIdentity)> {
    std::env::split_paths(path)
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join("codex"))
        .find_map(|candidate| {
            let target = candidate.canonicalize().ok()?;
            if target.starts_with(workspace) {
                return None;
            }
            let metadata = target.symlink_metadata().ok()?;
            (metadata.is_file() && metadata.mode() & 0o111 != 0)
                .then(|| (target, FileIdentity::from(&metadata)))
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
            .arg("app-server")
            .args(CODEX_PRIVATE_CONFIG);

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
