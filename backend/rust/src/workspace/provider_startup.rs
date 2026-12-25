mod codex_lists;

use super::provider_settings::{has_native_codex, read_config};
use omb_backend::engine::provider_fleet::{ProviderFleet, ProviderInstance, provider_fleet};
use omb_backend::engine::{
    claude_invocation::{
        Entries, bot_box_requested, executable_identity, parse_version, resolve_cli,
        strip_credentials, version_line,
    },
    codex_catalog, codex_login, droid_catalog, grok_catalog, hermes_catalog, kimi_catalog,
    pi_catalog, provider_view, qwen_catalog, startup_catalog,
};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{File, Metadata};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::process::Command;
use tokio::sync::{Mutex, watch};

const CODEX_READ_DEADLINE: Duration = Duration::from_secs(8);
const PI_READ_DEADLINE: Duration = Duration::from_secs(15);
const DROID_READ_DEADLINE: Duration = Duration::from_secs(15);
const PICKER_REFRESH_DEADLINE: Duration = Duration::from_secs(9);

pub(crate) struct CodexLogins {
    observed: RwLock<HashMap<String, LoginResult>>,
    refresh: watch::Sender<Refresh>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Refresh {
    Idle(u64),
    Pending(u64),
    Closed,
}

impl Default for CodexLogins {
    fn default() -> Self {
        Self {
            observed: RwLock::default(),
            refresh: watch::Sender::new(Refresh::Pending(1)),
        }
    }
}

struct LoginResult {
    account: AccountHome,
    stamp: String,
    snapshot: Value,
}

#[derive(PartialEq, Eq)]
struct AccountHome {
    home: PathBuf,
    home_identity: (u64, u64),
    codex: Option<CodexHome>,
}

#[derive(PartialEq, Eq)]
struct CodexHome {
    path: PathBuf,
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
        let configured = codex_home
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("CODEX_HOME").map(PathBuf::from))
            .filter(|path| !path.as_os_str().is_empty());
        if !home.is_absolute() || configured.as_ref().is_some_and(|path| !path.is_absolute()) {
            return None;
        }
        let home = home.canonicalize().ok()?;
        let home_metadata = home.metadata().ok()?;
        if !home_metadata.is_dir() {
            return None;
        }
        let path = configured.clone().unwrap_or_else(|| home.join(".codex"));
        let codex = match path.canonicalize() {
            Ok(path) => Some(CodexHome::read(path)?),
            Err(error)
                if configured.is_none()
                    && error.kind() == std::io::ErrorKind::NotFound
                    && path
                        .symlink_metadata()
                        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
            {
                None
            }
            Err(_) => return None,
        };
        Some(Self {
            home,
            home_identity: (home_metadata.dev(), home_metadata.ino()),
            codex,
        })
    }

    fn still_matches(&self, current: &Self, login: codex_login::Status) -> bool {
        self == current
            || (login == codex_login::Status::SignedOut
                && self.codex.is_none()
                && self.home == current.home
                && self.home_identity == current.home_identity
                && current.codex.as_ref().is_some_and(|home| {
                    home.path == self.home.join(".codex")
                        && home.auth_file.is_none()
                        && home.config_file.is_none()
                }))
    }
}

impl CodexHome {
    fn read(path: PathBuf) -> Option<Self> {
        let metadata = path.metadata().ok()?;
        let identity = |name| match path.join(name).metadata() {
            Ok(metadata) => Ok(Some(FileIdentity::from(&metadata))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        };
        metadata.is_dir().then_some(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            auth_file: identity("auth.json").ok()?,
            config_file: identity("config.toml").ok()?,
            path,
        })
    }
}

impl CodexLogins {
    pub(super) async fn refresh(&self) -> bool {
        let mut status = self.refresh.subscribe();
        let mut ticket = 0;
        self.refresh.send_if_modified(|state| match *state {
            Refresh::Idle(completed) => {
                ticket = completed + 1;
                *state = Refresh::Pending(ticket);
                true
            }
            Refresh::Pending(pending) => {
                ticket = pending;
                false
            }
            Refresh::Closed => false,
        });
        tokio::time::timeout(
            PICKER_REFRESH_DEADLINE,
            status.wait_for(|state| match *state {
                Refresh::Idle(completed) => completed >= ticket,
                Refresh::Pending(pending) => pending > ticket,
                Refresh::Closed => true,
            }),
        )
        .await
        .is_ok_and(|result| result.is_ok_and(|state| *state != Refresh::Closed))
    }

    pub(super) fn project(
        &self,
        fleet: &ProviderFleet,
        workspace: &Path,
        rows: &mut [Map<String, Value>],
    ) {
        let observed = self.observed.read().expect("Codex login results");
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

/// Whether an engine's CLI is installed. Reading the list of one that is runs a process.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Cli {
    Missing,
    Found,
}

/// Saves and announces every startup model list that is read without running a process. Pinned Node has these in its
/// event log before it listens, so this backend finishes them before it announces its port.
pub(crate) async fn run_before_listening(
    lease: &Mutex<WorkspaceLease>,
    stopping: &watch::Receiver<()>,
    workspace_events: Option<&super::Workspace>,
) {
    tokio::join!(
        refresh_listed(lease, stopping.clone(), workspace_events, Cli::Missing),
        refresh_claude(lease, stopping, workspace_events, Cli::Missing),
    );
}

/// Reads the lists that need a process, and engine logins, while the server runs.
pub(crate) async fn run(
    lease: Arc<Mutex<WorkspaceLease>>,
    stopping: watch::Receiver<()>,
    logins: Arc<CodexLogins>,
    workspace_events: Option<Arc<super::Workspace>>,
) {
    tokio::join!(
        refresh_listed(
            &lease,
            stopping.clone(),
            workspace_events.as_deref(),
            Cli::Found
        ),
        refresh_native(
            lease.clone(),
            stopping.clone(),
            logins,
            workspace_events.clone()
        ),
    );
}

async fn refresh_native(
    lease: Arc<Mutex<WorkspaceLease>>,
    mut stopping: watch::Receiver<()>,
    logins: Arc<CodexLogins>,
    workspace_events: Option<Arc<super::Workspace>>,
) {
    let mut requests = logins.refresh.subscribe();
    refresh_logins(&lease, stopping.clone(), &logins).await;
    logins.refresh.send_replace(Refresh::Idle(1));
    refresh_claude(&lease, &stopping, workspace_events.as_deref(), Cli::Found).await;
    refresh(lease.clone(), stopping.clone(), workspace_events.clone()).await;
    codex_lists::refresh(&lease, stopping.clone(), workspace_events.as_deref()).await;
    loop {
        let next = tokio::select! {
            biased;
            _ = stopping.changed() => break,
            result = requests.wait_for(|state| matches!(state, Refresh::Pending(_))) => {
                match result.as_deref() {
                    Ok(Refresh::Pending(next)) => *next,
                    _ => break,
                }
            },
        };
        refresh_logins(&lease, stopping.clone(), &logins).await;
        logins.refresh.send_replace(Refresh::Idle(next));
    }
    logins.refresh.send_replace(Refresh::Closed);
}

fn app_build() -> String {
    let package: Value =
        serde_json::from_str(include_str!("../../../../package.json")).expect("root package");
    let version = std::env::var("OMB_APP_VERSION").ok();
    version
        .as_deref()
        .map(str::trim)
        .filter(|version| !version.is_empty())
        .or_else(|| package["version"].as_str())
        .unwrap_or("unknown")
        .to_owned()
}

/// What every engine read of one startup shares.
struct Startup<'a> {
    lease: &'a Mutex<WorkspaceLease>,
    stopping: watch::Receiver<()>,
    workspace_events: Option<&'a super::Workspace>,
    host: Entries<String>,
    build: String,
    workspace: PathBuf,
    config_bytes: Vec<u8>,
}

fn cli_name<'a>(entry: &'a ProviderInstance, default: &'a str) -> &'a str {
    entry
        .cli_path()
        .map(str::trim)
        .filter(|cli| !cli.is_empty())
        .unwrap_or(default)
}

/// Only these drivers' reads depend on their CLI; every other one listed runs nothing.
fn listed_cli(entry: &ProviderInstance, env: &Entries<String>) -> Cli {
    let default = match entry.driver.as_str() {
        "piAgent" => "pi",
        "kimiAgent" => "kimi",
        "grokAgent" => "grok",
        "qwenAgent" => "qwen",
        "droidAgent" => "droid",
        "hermesAgent" if hermes_catalog::runs_acp(env) => "hermes",
        _ => return Cli::Missing,
    };
    let cli = cli_name(entry, default);
    match env.get("PATH") {
        Some(path) if resolve_cli(cli, OsStr::new(path), &entry.id).is_ok() => Cli::Found,
        _ => Cli::Missing,
    }
}

async fn refresh_listed(
    lease: &Mutex<WorkspaceLease>,
    stopping: watch::Receiver<()>,
    workspace_events: Option<&super::Workspace>,
    cli: Cli,
) {
    let mut host: Entries<String> = std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    if bot_box_requested(&host) || host.contains("OMB_CLOUD_ROLE") {
        return;
    }
    strip_credentials(&mut host);
    let build = app_build();
    let (workspace, config_bytes, instances) = {
        let held = lease.lock().await;
        let Ok(root) = held.ensure_current().and_then(|()| held.open_root()) else {
            return;
        };
        let Ok(config_bytes) = read_config(&root) else {
            return;
        };
        let Ok(fleet) = provider_fleet(&config_bytes) else {
            return;
        };
        let config: Value = serde_json::from_slice(&config_bytes).unwrap_or_default();
        let instances: Vec<_> = fleet
            .instances
            .into_iter()
            .filter(|entry| {
                matches!(
                    entry.driver.as_str(),
                    "piAgent"
                        | "kimiAgent"
                        | "qwenAgent"
                        | "clineAgent"
                        | "droidAgent"
                        | "grokAgent"
                        | "grokBuild"
                        | "hermesAgent"
                        | "codex"
                ) && (entry.driver != "codex"
                    || (!truthy(&config["instances"][&entry.id]["endpoint"])
                        && !truthy(&config["instances"][&entry.id]["managed"])
                        && !entry.allows_anonymous_codex_catalog()))
                    && entry.enabled
                    && !entry.hidden
                    && config["instances"][&entry.id]["environment"].is_null()
                    && listed_cli(entry, &host) == cli
            })
            .collect();
        (held.directory().to_owned(), config_bytes, instances)
    };
    let startup = Startup {
        lease,
        stopping,
        workspace_events,
        host,
        build,
        workspace,
        config_bytes,
    };
    if cli == Cli::Missing {
        // Side by side: each may wait out a model server on this computer that does not answer.
        let reads = instances
            .into_iter()
            .map(|entry| refresh_instance(&startup, entry));
        futures_util::future::join_all(reads).await;
        return;
    }
    for entry in instances {
        if !refresh_instance(&startup, entry).await {
            return;
        }
    }
}

/// False once the server stops or the workspace or its settings changed.
async fn refresh_instance(startup: &Startup<'_>, entry: ProviderInstance) -> bool {
    let Startup {
        lease,
        stopping,
        workspace_events,
        host,
        build,
        workspace,
        config_bytes,
    } = startup;
    let workspace_events = *workspace_events;
    let Some(observed_at) = unix_ms() else {
        return false;
    };
    let mut env = host.clone();
    let saved = {
        let held = lease.lock().await;
        if stopping.has_changed().unwrap_or(true) {
            return false;
        }
        let Ok(root) = held.ensure_current().and_then(|()| held.open_root()) else {
            return false;
        };
        let saved = startup_catalog::read_instance(&root, &entry.id)
            .ok()
            .flatten();
        let config_mtime = (entry.driver == "droidAgent")
            .then(|| droid_settings_mtime(&env))
            .flatten();
        if saved
            .as_ref()
            .is_some_and(|saved| saved.fresh(observed_at, build, false, config_mtime))
        {
            return true;
        }
        if entry.driver == "piAgent" {
            pi_catalog::use_own_agent_dir(&mut env, workspace, &entry.id);
        } else if matches!(entry.driver.as_str(), "kimiAgent" | "grokAgent")
            && workspace
                .join("providers/model-manifest/model-manifest.json")
                .symlink_metadata()
                .is_ok()
        {
            return true;
        }
        saved
    };
    if entry.driver == "codex" {
        // A ChatGPT plan's models are read from the account, apart from this.
        if !save_refresh(
            lease,
            stopping,
            workspace_events,
            workspace,
            config_bytes,
            &entry.id,
            None,
            observed_at,
            build,
        )
        .await
        {
            return false;
        }
        return true;
    }
    if entry.driver == "clineAgent" && !cline_unconfigured(&env) {
        return true;
    }
    if entry.driver == "grokBuild" {
        // Grok Build reads its models from its account, which this backend does not ask. Signed out, Node's read
        // fails, so the saved list, else the bundled one, stays for the next start.
        let signed_in = ["GROK_BUILD_API_KEY", "CURSOR_API_KEY"]
            .iter()
            .any(|name| std::env::var(name).is_ok_and(|value| !value.trim().is_empty()))
            || workspace
                .join("providers/grok-build")
                .join(format!("{:x}", Sha256::digest(&entry.id)))
                .join("credentials.json")
                .symlink_metadata()
                .is_ok();
        if signed_in {
            return true;
        }
        let refreshed = saved
            .map(|saved| saved.catalog)
            .or_else(|| provider_view::bundled_engine_catalog("grokBuild"))
            .map(|catalog| pi_catalog::Refreshed {
                catalog,
                confirmed: false,
            });
        if !save_refresh(
            lease,
            stopping,
            workspace_events,
            workspace,
            config_bytes,
            &entry.id,
            refreshed,
            observed_at,
            build,
        )
        .await
        {
            return false;
        }
        return true;
    }
    if entry.driver == "droidAgent" {
        let cli = env.get("PATH").and_then(|path| {
            resolve_cli(cli_name(&entry, "droid"), OsStr::new(path), &entry.id).ok()
        });
        let config: Value = serde_json::from_slice(config_bytes).unwrap_or_default();
        let env = droid_catalog::child_env(
            &env,
            std::env::var("FACTORY_API_KEY").ok(),
            droid_catalog::usage_data_on(&config, host),
        );
        let mut stopped = stopping.clone();
        let Ok(refreshed) = droid_catalog::refresh(
            cli.as_deref().map(Path::new),
            &env,
            saved.as_ref().map(|saved| &saved.catalog),
            DROID_READ_DEADLINE,
            async {
                let _ = stopped.changed().await;
            },
        )
        .await
        else {
            return false;
        };
        return save_refresh(
            lease,
            stopping,
            workspace_events,
            workspace,
            config_bytes,
            &entry.id,
            refreshed,
            observed_at,
            build,
        )
        .await;
    }
    if entry.driver != "piAgent" {
        let mut stopped = stopping.clone();
        let read = async {
            match entry.driver.as_str() {
                "kimiAgent" => kimi_catalog::refresh(&env).await,
                "grokAgent" => grok_catalog::refresh(&env).await,
                "qwenAgent" => qwen_catalog::refresh(&env).await,
                "hermesAgent" => {
                    let cli = entry.cli_path().filter(|cli| !cli.is_empty());
                    hermes_catalog::refresh(cli.unwrap_or("hermes"), &env).await
                }
                _ => cline_unconfigured(&env).then(|| {
                    startup_catalog::ModelCatalog::from_value(json!({
                        "default": "cline-default",
                        "options": [{"id": "cline-default", "label": "Cline default (configured)"}],
                    }))
                }).flatten(),
            }
        };
        let read = tokio::select! {
            biased;
            _ = stopped.changed() => return false,
            catalog = read => catalog,
        };
        let refreshed = match read {
            Some(catalog) if !catalog.options().is_empty() => Some(pi_catalog::Refreshed {
                catalog,
                confirmed: true,
            }),
            _ => saved.map(|saved| pi_catalog::Refreshed {
                catalog: saved.catalog,
                confirmed: false,
            }),
        };
        if !save_refresh(
            lease,
            stopping,
            workspace_events,
            workspace,
            config_bytes,
            &entry.id,
            refreshed,
            observed_at,
            build,
        )
        .await
        {
            return false;
        }
        return true;
    }
    let cli = entry
        .cli_path()
        .map(str::trim)
        .filter(|cli| !cli.is_empty())
        .unwrap_or("pi");
    let cli = env
        .get("PATH")
        .and_then(|path| resolve_cli(cli, OsStr::new(path), &entry.id).ok());
    let mut stopped = stopping.clone();
    let Ok(refreshed) = pi_catalog::refresh(
        cli.as_deref().map(Path::new),
        &env,
        saved.as_ref().map(|saved| &saved.catalog),
        PI_READ_DEADLINE,
        async {
            let _ = stopped.changed().await;
        },
    )
    .await
    else {
        return false;
    };
    save_refresh(
        lease,
        stopping,
        workspace_events,
        workspace,
        config_bytes,
        &entry.id,
        refreshed,
        observed_at,
        build,
    )
    .await
}

/// Announces a startup refresh that ran, saving its list when it has one; false once the workspace or its settings changed.
#[allow(clippy::too_many_arguments)]
async fn save_refresh(
    lease: &Mutex<WorkspaceLease>,
    stopping: &watch::Receiver<()>,
    workspace_events: Option<&super::Workspace>,
    workspace: &Path,
    config_bytes: &[u8],
    id: &str,
    refreshed: Option<pi_catalog::Refreshed>,
    observed_at: f64,
    build: &str,
) -> bool {
    let held = lease.lock().await;
    if stopping.has_changed().unwrap_or(true) {
        return false;
    }
    let Ok(root) = held.ensure_current().and_then(|()| held.open_root()) else {
        return false;
    };
    if !read_config(&root).is_ok_and(|latest| latest == config_bytes) {
        return false;
    }
    if let Some(refreshed) = refreshed {
        let checked_at = if refreshed.confirmed {
            observed_at
        } else {
            0.0
        };
        let _ = startup_catalog::write_instance(&root, id, &refreshed.catalog, checked_at, build);
    }
    if let Some(events) = workspace_events
        && has_bots(workspace)
    {
        events.publish_provider_refresh(&root);
    }
    true
}

fn truthy(value: &Value) -> bool {
    !matches!(value, Value::Null | Value::Bool(false))
        && value.as_str() != Some("")
        && value.as_f64() != Some(0.0)
}

/// When Droid's `settings.json` last changed, in milliseconds since the epoch.
fn droid_settings_mtime(env: &Entries<String>) -> Option<f64> {
    let home = ["FACTORY_HOME_OVERRIDE", "HOME", "USERPROFILE"]
        .iter()
        .find_map(|name| env.get(name).filter(|value| !value.is_empty()))?;
    let modified = Path::new(home)
        .join(".factory/settings.json")
        .metadata()
        .ok()?
        .modified()
        .ok()?;
    Some(modified.duration_since(UNIX_EPOCH).ok()?.as_secs_f64() * 1000.0)
}

/// Cline lists only its default model for someone who has not set it up. Who has set it up gets Cline's recommended
/// models from cline.bot, which this backend does not read.
fn cline_unconfigured(env: &Entries<String>) -> bool {
    let set = |name| env.get(name).filter(|value| !value.is_empty());
    if std::env::var_os("CLINE_API_KEY").is_some()
        || [
            "CLINE_PROVIDER_SETTINGS_PATH",
            "CLINE_DATA_DIR",
            "CLINE_DIR",
        ]
        .iter()
        .any(|name| set(name).is_some())
    {
        return false;
    }
    set("HOME").is_some_and(|home| {
        Path::new(home)
            .join(".cline/data/settings/providers.json")
            .symlink_metadata()
            .is_err()
    })
}

/// Node has the first start wait for each engine's list instead of announcing it.
fn has_bots(workspace: &Path) -> bool {
    std::fs::read(workspace.join("bots.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .is_some_and(|bots| bots.as_array().is_some_and(|bots| !bots.is_empty()))
}

async fn refresh_claude(
    lease: &Mutex<WorkspaceLease>,
    stopping: &watch::Receiver<()>,
    workspace_events: Option<&super::Workspace>,
    installed: Cli,
) {
    let Some(home) = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    else {
        return;
    };
    let absent = |path: &Path| {
        path.symlink_metadata()
            .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
    };
    if [
        ".claude/settings.json",
        ".claude/.config.json",
        ".claude.json",
    ]
    .iter()
    .any(|name| !absent(&home.join(name)))
        || std::env::vars_os().any(|(name, _)| {
            let name = name.to_string_lossy();
            name.starts_with("ANTHROPIC_")
                || name.starts_with("CLAUDE_")
                || name == "OMB_CLOUD_IMAGE"
        })
    {
        return;
    }
    let Some(observed_at) = unix_ms() else {
        return;
    };
    let build = &app_build();
    let (config_bytes, candidates) = {
        let held = lease.lock().await;
        if stopping.has_changed().unwrap_or(true)
            || !absent(
                &held
                    .directory()
                    .join("providers/model-manifest/model-manifest.json"),
            )
        {
            return;
        }
        let Ok(root) = held.ensure_current().and_then(|()| held.open_root()) else {
            return;
        };
        let Ok(config_bytes) = read_config(&root) else {
            return;
        };
        let Ok(config) = serde_json::from_slice::<Value>(&config_bytes) else {
            return;
        };
        let Some(mut instances) = config["instances"].as_object().cloned() else {
            return;
        };
        if !instances.contains_key("claudeApi")
            && provider_fleet(&config_bytes)
                .is_ok_and(|fleet| fleet.instances.iter().any(|entry| entry.id == "claudeApi"))
        {
            instances.insert(
                "claudeApi".to_owned(),
                json!({"driver": "claudeAgent", "config": {"requireApiKey": true}}),
            );
        }
        let candidates: Vec<_> = instances
            .iter()
            .filter_map(|(id, instance)| {
                let settings = &instance["config"];
                if instance["driver"] != "claudeAgent"
                    || instance["enabled"] == false
                    || !instance["environment"].is_null()
                    || [
                        "managed",
                        "managedModels",
                        "endpointModels",
                        "configDir",
                        "bedrock",
                    ]
                    .iter()
                    .any(|key| !settings[key].is_null())
                {
                    return None;
                }
                let entry = startup_catalog::read_instance(&root, id).ok()?;
                if entry.as_ref().is_some_and(|entry| {
                    entry.fresh(observed_at, build, false, None)
                        || entry.catalog.options().iter().any(|option| {
                            ["custom", "provider", "orgBlocked", "loaded"]
                                .iter()
                                .any(|key| option.contains_key(*key))
                        })
                }) {
                    return None;
                }
                let cli = match settings.get("cli") {
                    None | Some(Value::Null) => "claude",
                    Some(Value::String(cli)) => cli,
                    _ => return None,
                };
                Some((id.clone(), cli.to_owned(), entry))
            })
            .collect();
        (config_bytes, candidates)
    };
    let mut env: Entries<String> = Entries::default();
    for name in ["HOME", "PATH"] {
        if let Ok(value) = std::env::var(name) {
            env.set(name.to_owned(), value);
        }
    }
    let dispatching = std::env::var("OMB_CLAUDE_DISPATCH").as_deref() == Ok("1");
    for (id, cli, entry) in candidates {
        if stopping.has_changed().unwrap_or(true) {
            return;
        }
        let resolved = env
            .get("PATH")
            .and_then(|path| resolve_cli(&cli, OsStr::new(path), &id).ok());
        let found = resolved.is_some();
        if found != (installed == Cli::Found) || (found && entry.is_none() && !dispatching) {
            continue;
        }
        let version = if let Some(path) = resolved {
            let path = Path::new(&path);
            let identity = executable_identity(path).ok();
            let version = version_line(path, &env).await.ok();
            version
                .filter(|_| identity.is_some() && identity == executable_identity(path).ok())
                .as_deref()
                .and_then(parse_version)
        } else {
            None
        };
        let Some(catalog) = provider_view::bundled_claude_catalog(version) else {
            continue;
        };
        let held = lease.lock().await;
        if stopping.has_changed().unwrap_or(true) {
            return;
        }
        let Ok(root) = held.ensure_current().and_then(|()| held.open_root()) else {
            return;
        };
        if !read_config(&root).is_ok_and(|latest| latest == config_bytes) {
            return;
        }
        if !startup_catalog::read_instance(&root, &id).is_ok_and(|current| current == entry) {
            continue;
        }
        // Node cannot read the account's models without the CLI, so it keeps the list unconfirmed.
        let checked_at = if found { observed_at } else { 0.0 };
        if startup_catalog::write_instance(&root, &id, &catalog, checked_at, build).is_ok()
            && let Some(workspace) = workspace_events
        {
            workspace.publish_provider_refresh(&root);
        }
    }
}

async fn refresh_logins(
    lease: &Mutex<WorkspaceLease>,
    mut stopping: watch::Receiver<()>,
    logins: &CodexLogins,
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
    let configured: HashSet<_> = fleet
        .instances
        .iter()
        .map(|entry| entry.id.as_str())
        .collect();
    logins
        .observed
        .write()
        .expect("Codex login results")
        .retain(|id, _| configured.contains(id.as_str()));
    let accounts: Vec<_> = fleet
        .native_codex_instances()
        .filter_map(|entry| Some((entry.id.clone(), AccountHome::select(entry)?)))
        .filter(|(_, account)| account.codex.is_some() || !account.home.starts_with(&workspace))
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
    let command = |home: &Path, codex_home: Option<&Path>| {
        let mut command = Command::new(cli);
        command
            .env_clear()
            .env("PATH", &path)
            .env("HOME", home)
            .env("TMPDIR", scratch.path())
            .current_dir(scratch.path());
        if let Some(codex_home) = codex_home {
            command.env("CODEX_HOME", codex_home);
        }
        command
    };
    if stopping.has_changed().unwrap_or(true) {
        return;
    }
    let Ok(Some(version)) = codex_login::version(
        &mut command(scratch.path(), Some(scratch.path())),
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
            command(
                &account.home,
                account.codex.as_ref().map(|home| home.path.as_path()),
            )
            .args(CODEX_PRIVATE_CONFIG),
            CODEX_READ_DEADLINE,
            async {
                let _ = stopping.changed().await;
            },
        )
        .await
        else {
            continue;
        };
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
        let Some(current_account) = current
            .native_codex_instances()
            .find(|entry| entry.id == id)
            .and_then(AccountHome::select)
        else {
            continue;
        };
        if !account.still_matches(&current_account, login.status)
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
        let mut observed = logins.observed.write().expect("Codex login results");
        if login.busy
            && observed
                .get(&id)
                .is_some_and(|previous| previous.account == account && previous.stamp == stamp)
        {
            continue;
        }
        observed.insert(
            id,
            LoginResult {
                account: current_account,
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
