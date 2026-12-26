//! The model lists of single Codex instances: a ChatGPT plan's from the account, a native one's from its own CLI.

use super::{
    AccountHome, CODEX_READ_DEADLINE, FileIdentity, app_build, executable, has_bots, host_path,
    read_config, unix_ms,
};
use omb_backend::bot_link::dial;
use omb_backend::engine::claude_invocation::{Entries, bot_box_requested, strip_credentials};
use omb_backend::engine::provider_fleet::{ProviderInstance, provider_fleet};
use omb_backend::engine::{codex_catalog, startup_catalog};
use omb_backend::js_data::trim;
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::{Mutex, watch};

/// The only address a ChatGPT plan's token is sent to. Pinned Node reads no setting or variable that changes it.
const PLAN_API: &str = "https://api.openai.com";
const DIRECT_SCOPE: &str = "chatgpt.tokens.use.direct";
const PLAN_DEADLINE: Duration = Duration::from_secs(15);
const PLAN_ANSWER_MAX: usize = 1024 * 1024;
const FILE_MAX: u64 = 512_000;

enum Source {
    Plan(FileIdentity),
    Native {
        account: Box<AccountHome>,
        selection: NativeSelection,
    },
}

impl Source {
    fn still_current(&self, workspace: &Path, entry: &ProviderInstance) -> bool {
        match self {
            Self::Plan(original) => plan_identity(workspace, &entry.id).as_ref() == Some(original),
            Self::Native { account, .. } => {
                AccountHome::select(entry).as_ref() == Some(account.as_ref())
            }
        }
    }
}

fn plan_directory(data: &Path, instance: &str) -> PathBuf {
    data.join("providers/chatgpt-plan")
        .join(format!("{:x}", Sha256::digest(instance)))
}

fn plan_identity(data: &Path, instance: &str) -> Option<FileIdentity> {
    let metadata = plan_directory(data, instance)
        .join("credentials.json")
        .symlink_metadata()
        .ok()?;
    metadata.is_file().then(|| FileIdentity::from(&metadata))
}

pub(super) async fn refresh(
    lease: &Mutex<WorkspaceLease>,
    mut stopping: watch::Receiver<()>,
    workspace_events: Option<&super::super::Workspace>,
) {
    let host: Entries<String> = std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    // A hosted or cloud server signs plan accounts in through Codex's own device login instead.
    if bot_box_requested(&host)
        || [
            "OMB_CLOUD_ROLE",
            "OMB_CLOUD_MACHINE_ID",
            "OMB_CLOUD_ADMIN_URL",
            "OMB_CLOUD_BOOTSTRAP_SECRET",
            "OMB_ADMIN_URL",
            "OMB_ADMIN_WORKSPACE",
            "OMB_ADMIN_MEMBERSHIP",
        ]
        .iter()
        .any(|name| host.contains(name))
    {
        return;
    }
    let build = app_build();
    let (workspace, config_bytes, sources) = {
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
        let native: Vec<_> = fleet
            .native_codex_instances()
            .map(|entry| entry.id.clone())
            .collect();
        let now = unix_ms().unwrap_or_default();
        let sources: Vec<_> = fleet
            .instances
            .into_iter()
            .filter(|entry| entry.driver == "codex" && entry.enabled && !entry.hidden)
            .filter(|entry| {
                !startup_catalog::read_instance(&root, &entry.id)
                    .ok()
                    .flatten()
                    .is_some_and(|saved| saved.fresh(now, &build, false, None))
            })
            .filter_map(|entry| {
                let saved = &config["instances"][&entry.id];
                let source = if plan(&entry.id, saved) {
                    if !saved["environment"].is_null() {
                        return None;
                    }
                    plan_identity(held.directory(), &entry.id).map(Source::Plan)
                } else if native.contains(&entry.id) && home_overrides_only(saved) {
                    native_source(&root, &entry)
                } else {
                    None
                };
                Some((entry, source?))
            })
            .collect();
        (held.directory().to_owned(), config_bytes, sources)
    };
    for (entry, source) in sources {
        if !source.still_current(&workspace, &entry) {
            continue;
        }
        let Some(observed_at) = unix_ms() else {
            return;
        };
        let (catalog, checked_at) = tokio::select! {
            biased;
            _ = stopping.changed() => return,
            found = async {
                match &source {
                    Source::Plan(_) => (
                        plan_models(&workspace, &entry.id, PLAN_API, observed_at).await,
                        observed_at,
                    ),
                    // Pinned Node also lists models served on this computer, which are not asked for here: a list
                    // saved without them is marked as not confirmed, so Node reads its own.
                    Source::Native { account, selection } => {
                        let codex_home = account.codex.as_ref().map(|codex| codex.path.as_path());
                        let catalog = native_models(&host, &workspace, &account.home, codex_home).await;
                        (catalog.and_then(|catalog| selection.apply(catalog)), 0.0)
                    }
                }
            } => found,
        };
        let Some(catalog) = catalog else {
            continue;
        };
        let held = lease.lock().await;
        let Ok(root) = held.ensure_current().and_then(|()| held.open_root()) else {
            return;
        };
        if !read_config(&root).is_ok_and(|latest| latest == config_bytes) {
            return;
        }
        if !source.still_current(&workspace, &entry) {
            continue;
        }
        if startup_catalog::write_instance(&root, &entry.id, &catalog, checked_at, &build).is_ok()
            && let Some(events) = workspace_events
            && has_bots(&workspace)
        {
            events.publish_provider_refresh(&root);
        }
    }
}

fn plan(id: &str, saved: &Value) -> bool {
    saved["config"]["authMode"] == "chatgpt-plan" || (id == "chatgpt" && saved.is_null())
}

fn home_overrides_only(saved: &Value) -> bool {
    saved["environment"].is_null()
        || saved["environment"].as_object().is_some_and(|env| {
            env.iter().all(|(key, value)| {
                matches!(key.as_str(), "HOME" | "CODEX_HOME") && value.is_string()
            })
        })
}

/// A native instance whose list this server reads as Node does: nothing in its Codex home adds or renames a model, and
/// the saved list holds none of Node's additions that a new read would drop.
fn native_source(root: &std::fs::File, entry: &ProviderInstance) -> Option<Source> {
    let account = AccountHome::select(entry)?;
    let selection = match &account.codex {
        Some(codex) => native_default(&codex.path).ok()?,
        None => NativeSelection::default(),
    };
    let custom = startup_catalog::read_instance(root, &entry.id)
        .ok()?
        .is_some_and(|saved| {
            saved
                .catalog
                .options()
                .iter()
                .any(|option| option.get("custom") == Some(&Value::Bool(true)))
        });
    (!custom).then(|| Source::Native {
        selection,
        account: Box::new(account),
    })
}

#[derive(Default, Debug, PartialEq, Eq)]
struct NativeSelection {
    model: Option<String>,
    openai: bool,
}

impl NativeSelection {
    fn apply(
        &self,
        mut catalog: startup_catalog::ModelCatalog,
    ) -> Option<startup_catalog::ModelCatalog> {
        if let Some(model) = &self.model {
            if catalog
                .options()
                .iter()
                .any(|option| option["id"] == model.as_str())
            {
                catalog.default.clone_from(model);
            } else if self.openai {
                // Pinned Node adds an openai::model custom row for an unlisted explicit provider selection.
                return None;
            }
        }
        Some(catalog)
    }
}

fn native_default(home: &Path) -> Result<NativeSelection, ()> {
    let missing = |error: &std::io::Error| error.kind() == std::io::ErrorKind::NotFound;
    let config = match read_small(&home.join("config.toml")) {
        Ok(text) => text,
        Err(error) if missing(&error) => String::new(),
        Err(_) => return Err(()),
    };
    let mut selection = NativeSelection::default();
    let mut root = true;
    for line in config.lines().map(trim) {
        if line.starts_with("[model_providers.") {
            return Err(());
        }
        if line.starts_with('[') && line.ends_with(']') {
            root = false;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match trim(key) {
            "model_catalog_json" => return Err(()),
            "model_provider" if !root => return Err(()),
            key @ ("model" | "model_provider") if root => {
                let value = trim(value);
                let value = match value.chars().next() {
                    Some(quote @ ('"' | '\'')) => value[1..].strip_suffix(quote).unwrap_or(value),
                    _ => trim(value.split_once(" #").map_or(value, |(id, _)| id)),
                };
                if key == "model_provider" {
                    if value != "openai" {
                        return Err(());
                    }
                    selection.openai = true;
                } else if !value.is_empty() {
                    selection.model = Some(value.to_owned());
                }
            }
            _ => {}
        }
    }
    let has = |directory: &Path, suffix: &str| match std::fs::read_dir(directory) {
        Ok(mut entries) => entries.any(|entry| {
            entry.map_or(true, |entry| {
                entry.file_name().to_string_lossy().ends_with(suffix)
            })
        }),
        Err(error) => !missing(&error),
    };
    if has(home, ".config.toml") || has(&home.join("model-catalogs"), ".json") {
        return Err(());
    }
    Ok(selection)
}

fn read_small(path: &Path) -> std::io::Result<String> {
    let mut text = String::new();
    let metadata = path.symlink_metadata()?;
    if !metadata.is_file() || metadata.len() > FILE_MAX {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    std::fs::File::open(path)?
        .take(FILE_MAX)
        .read_to_string(&mut text)?;
    Ok(text)
}

async fn native_models(
    host: &Entries<String>,
    workspace: &Path,
    home: &Path,
    codex_home: Option<&Path>,
) -> Option<startup_catalog::ModelCatalog> {
    let path = host_path(workspace)?;
    let (cli, _) = executable(&path, workspace)?;
    let mut env = host.clone();
    strip_credentials(&mut env);
    for name in [
        "OPENAI_API_KEY",
        "OPENMAUSBOT_CHATGPT_TOKEN",
        "OPENMAUSBOT_CODEX_API_KEY",
        "CODEX_HOME",
    ] {
        env.remove(name);
    }
    for _ in 0..2 {
        let mut command = Command::new(&cli);
        command
            .env_clear()
            .envs(env.iter())
            .env("PATH", &path)
            .env("HOME", home)
            .current_dir(home)
            .arg("app-server");
        if let Some(codex_home) = codex_home {
            command.env("CODEX_HOME", codex_home);
        }
        if let Ok(Some(catalog)) = codex_catalog::read(&mut command, CODEX_READ_DEADLINE).await {
            return Some(catalog);
        }
    }
    None
}

/// Node's `ChatGptPlanAuthController.models` with a token that still holds. One that needs renewing is left alone: a
/// renewal spends the stored refresh token, which this server cannot verify the successor of.
async fn plan_models(
    data: &Path,
    instance: &str,
    api: &str,
    now: f64,
) -> Option<startup_catalog::ModelCatalog> {
    let directory = plan_directory(data, instance);
    let record: Value =
        omb_backend::json_input::from_str(&read_small(&directory.join("credentials.json")).ok()?)
            .ok()?;
    let token = usable_token(&record, now)?;
    let refused: Vec<String> = match read_small(&directory.join("refused-models.json")) {
        Ok(text) => {
            let saved: Value = omb_backend::json_input::from_str(&text).ok()?;
            saved.as_object()?;
            if saved["subject"] == record["subject"] {
                saved["models"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|model| model.as_str().map(str::to_owned))
                    .collect()
            } else {
                Vec::new()
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(_) => return None,
    };
    let request = hyper::Request::builder()
        .method("GET")
        .uri("/v1/models")
        .header("authorization", format!("Bearer {token}"));
    let body = dial::get(api, request, PLAN_ANSWER_MAX, PLAN_DEADLINE).await?;
    listed(&omb_backend::json_input::from_slice(&body).ok()?, &refused)
}

fn text(value: &Value, max: usize) -> Option<&str> {
    value
        .as_str()
        .filter(|text| !text.is_empty() && text.encode_utf16().count() <= max)
}

fn usable_token(record: &Value, now: f64) -> Option<&str> {
    let client = text(&record["clientId"], 256)?;
    if client == "dynamic_agent_client"
        || text(&record["subject"], 512).is_none()
        || text(&record["hostId"], 128).is_none()
        || record
            .get("email")
            .is_some_and(|email| text(email, 320).is_none())
    {
        return None;
    }
    let tokens = &record["tokens"];
    let access = text(&tokens["access"], 65_536)?;
    text(&tokens["id"], 65_536)?;
    let refresh = tokens["refresh"].as_str()?;
    let scopes = tokens["scopes"].as_array()?;
    if refresh.is_empty()
        || refresh.encode_utf16().count() > 65_536
        || !scopes.iter().all(|scope| text(scope, 256).is_some())
        || !scopes.iter().any(|scope| scope == DIRECT_SCOPE)
    {
        return None;
    }
    let expires = tokens["expiresAt"].as_f64()?;
    let not_before = match tokens.get("earliestRefreshAt") {
        Some(value) => value.as_f64()?,
        None => 0.0,
    };
    (expires > now + 60_000.0 || (not_before > now && expires > now)).then_some(access)
}

fn listed(body: &Value, refused: &[String]) -> Option<startup_catalog::ModelCatalog> {
    let mut options: Vec<Value> = Vec::new();
    for row in body["models"].as_array()? {
        let (Some(slug), Some(label)) = (text(&row["slug"], 256), text(&row["display_name"], 256))
        else {
            continue;
        };
        if row["visibility"] != "list"
            || slug
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || c == '\u{feff}')
            || options.iter().any(|option| option["id"] == slug)
            || refused.iter().any(|model| model == slug)
        {
            continue;
        }
        options.push(json!({"id": slug, "label": label}));
    }
    let default = options.first()?["id"].clone();
    startup_catalog::ModelCatalog::from_value(json!({"default": default, "options": options}))
}

#[cfg(test)]
#[path = "codex_lists_tests.rs"]
mod tests;
