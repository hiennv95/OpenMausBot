use super::provider_settings;
use omb_backend::engine::{codex_catalog, startup_catalog};
use omb_backend::workspace_lease::WorkspaceLease;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::process::Command;
use tokio::sync::{Mutex, watch};

const CODEX_READ_DEADLINE: Duration = Duration::from_secs(8);

#[derive(Deserialize)]
struct ProviderConfig {
    #[serde(default)]
    instances: HashMap<String, Value>,
}

fn has_native_codex(directory: &Path) -> bool {
    let Ok(bytes) = provider_settings::read_config(directory) else {
        return false;
    };
    let Ok(config) = serde_json::from_slice::<ProviderConfig>(&bytes) else {
        return false;
    };
    config.instances.into_iter().any(|(id, row)| {
        let settings = &row["config"];
        row["driver"] == "codex"
            && row["enabled"] != false
            && row["hidden"] != true
            && id != "chatgpt"
            && settings["authMode"].is_null()
            && settings["endpoint"].is_null()
            && settings["managed"].is_null()
            && (settings["cli"].is_null() || settings["cli"] == "codex")
    })
}

fn executable(path: &OsStr, workspace: &Path) -> Option<PathBuf> {
    std::env::split_paths(path)
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join("codex"))
        .find_map(|candidate| {
            let target = candidate.canonicalize().ok()?;
            let info = target.metadata().ok()?;
            (!target.starts_with(workspace) && info.is_file() && info.mode() & 0o111 != 0)
                .then_some(target)
        })
}

fn unix_ms() -> Option<f64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_secs_f64() * 1000.0)
}

pub(crate) async fn refresh(lease: Arc<Mutex<WorkspaceLease>>, mut stopping: watch::Receiver<()>) {
    let Some(raw_path) = std::env::var_os("PATH") else {
        return;
    };
    let (path, cli) = {
        let held = tokio::select! {
            biased;
            _ = stopping.changed() => return,
            lease = lease.lock() => lease,
        };
        if !has_native_codex(held.directory()) {
            return;
        }
        let host_directories = std::env::split_paths(&raw_path)
            .filter(|directory| directory.is_absolute())
            .filter_map(|directory| directory.canonicalize().ok())
            .filter(|directory| !directory.starts_with(held.directory()));
        let Ok(path) = std::env::join_paths(host_directories) else {
            return;
        };
        let Some(cli) = executable(&path, held.directory()) else {
            return;
        };
        (path, cli)
    };
    let Ok(metadata) = cli.metadata() else {
        return;
    };
    let stamp = format!(
        "{}:{}:{}:{}:{}:{}",
        env!("CARGO_PKG_VERSION"),
        crate::environment::version_for(std::env::var("OMB_APP_VERSION").ok().as_deref()),
        metadata.dev(),
        metadata.ino(),
        metadata.mtime(),
        metadata.mtime_nsec(),
    );
    let Some(observed_at) = unix_ms() else {
        return;
    };
    {
        let held = tokio::select! {
            biased;
            _ = stopping.changed() => return,
            lease = lease.lock() => lease,
        };
        match startup_catalog::read_official_codex(held.directory()) {
            Ok(Some(entry)) if entry.fresh(observed_at, &stamp, false, None) => return,
            Err(_) => return,
            _ => {}
        }
    }
    let Ok(home) = tempfile::tempdir() else {
        return;
    };
    for _ in 0..2 {
        let mut command = Command::new(&cli);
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
            if has_native_codex(held.directory())
                && let Err(error) = startup_catalog::write_official_codex(
                    held.directory(),
                    &catalog,
                    observed_at,
                    &stamp,
                )
            {
                eprintln!(
                    "Codex official model cache refresh could not be saved ({:?})",
                    error.kind()
                );
            }
            return;
        }
    }
}
