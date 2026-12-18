use super::provider_settings::read_config;
use omb_backend::engine::{
    claude_invocation::{
        CliProbe, CliVersion, Entries, auth_status, executable_identity, version_line,
    },
    default_selection::{Candidate, select},
    provider_fleet::provider_fleet,
    provider_view::describe_instances,
};
use omb_backend::registry::{bots_without_model, give_bots_a_model};
use omb_backend::workspace_lease::WorkspaceLease;
use serde_json::{Value, json};
use std::{io, path::PathBuf};

/// Pinned Node's `refreshUnsetModelSelections` for the engines Rust can read: a bot with no model gets the default of
/// the best ready engine. Claude is probed; every other engine counts as the status Node last saved for it.
pub(super) async fn fill_unset_models(lease: &WorkspaceLease) -> io::Result<()> {
    if bots_without_model(lease)?.is_empty() {
        return Ok(());
    }
    let root = lease.open_root()?;
    let fleet = provider_fleet(&read_config(&root)?)?;
    let rows = describe_instances(&root, &fleet, None);
    let env: Entries<String> = std::env::vars().collect();
    let mut candidates = Vec::new();
    for entry in fleet
        .instances
        .iter()
        .filter(|entry| entry.enabled && !entry.hidden)
    {
        let Some(row) = rows
            .iter()
            .find(|row| row["instanceId"] == entry.id.as_str())
        else {
            continue;
        };
        let snapshot = &row["snapshot"];
        let (available, authenticated) = if entry.driver == "claudeAgent" {
            (
                claude_runs(entry.cli_path().unwrap_or("claude"), &env).await,
                None,
            )
        } else {
            (
                snapshot["state"] == "available",
                snapshot["authenticated"].as_bool(),
            )
        };
        candidates.push(Candidate {
            id: entry.id.clone(),
            driver: entry.driver.clone(),
            custom_access: entry.access.as_deref() == Some("custom"),
            enabled: true,
            available,
            unverified: snapshot["unverified"] == true,
            authenticated,
            default_model: row["models"]["default"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        });
    }
    if let Some((instance, model)) = select(&candidates) {
        give_bots_a_model(lease, instance, model)?;
    }
    Ok(())
}

async fn claude_runs(cli: &str, env: &Entries<String>) -> bool {
    let Some(path) = resolve(cli, env) else {
        return false;
    };
    CliProbe::read(&path, env)
        .await
        .is_ok_and(|probe| probe.version != CliVersion::Unread)
}

fn resolve(cli: &str, env: &Entries<String>) -> Option<PathBuf> {
    let direct = PathBuf::from(cli);
    if direct.is_absolute() {
        return Some(direct);
    }
    env.get("PATH")?
        .split(':')
        .map(|dir| PathBuf::from(dir).join(cli))
        .find(|path| path.is_absolute() && path.is_file())
}

type Cached = std::collections::HashMap<
    PathBuf,
    (
        omb_backend::engine::claude_invocation::ExecutableIdentity,
        Value,
    ),
>;
static SNAPSHOTS: std::sync::Mutex<Option<Cached>> = std::sync::Mutex::new(None);

/// The part of pinned Node's Claude snapshot that `--version` and `claude auth status --json` settle (`drivers/claude.ts`
/// `snapshot`). A read is kept for as long as the executable is the same file; `fresh` (`/api/instances?fresh=1`) rereads.
pub(super) async fn claude_snapshot(cli: &str, fresh: bool) -> Value {
    let env: Entries<String> = std::env::vars().collect();
    let Some(path) = resolve(cli, &env) else {
        return unavailable();
    };
    let Ok(identity) = executable_identity(&path) else {
        return unavailable();
    };
    if !fresh
        && let Some(Some((seen, snapshot))) = SNAPSHOTS
            .lock()
            .expect("snapshot cache")
            .as_ref()
            .map(|cached| cached.get(&path))
        && *seen == identity
    {
        return snapshot.clone();
    }
    let Ok(version) = version_line(&path, &env).await else {
        return unavailable();
    };
    let status = auth_status(&path, &env).await;
    let metered = env
        .get("CLAUDE_CODE_USE_BEDROCK")
        .is_some_and(|value| value == "1");
    let keyed = env
        .get("ANTHROPIC_API_KEY")
        .is_some_and(|value| !value.is_empty());
    let mut snapshot = json!({"state": "available", "version": version});
    if let Some(authenticated) = status.get("authenticated") {
        snapshot["authenticated"] = authenticated.clone();
    }
    let mut account = status.get("account").cloned();
    let api_key = account
        .as_ref()
        .is_some_and(|account| account["method"] == "api-key");
    if metered {
        snapshot["billing"] = json!("metered");
    } else if keyed || api_key {
        let mut merged = account.take().unwrap_or_else(|| json!({}));
        merged["method"] = json!("api-key");
        account = Some(merged);
        snapshot["billing"] = json!("metered");
    } else {
        snapshot["billing"] = json!("subscription");
    }
    if status["authenticated"] == true
        && let Some(account) = account
    {
        snapshot["account"] = account;
    }
    SNAPSHOTS
        .lock()
        .expect("snapshot cache")
        .get_or_insert_with(Default::default)
        .insert(path, (identity, snapshot.clone()));
    snapshot
}

fn unavailable() -> Value {
    json!({"state": "unavailable", "reason": "Claude Code is not installed or did not answer --version"})
}
