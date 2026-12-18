use super::provider_settings::read_config;
use omb_backend::engine::{
    claude_invocation::{CliProbe, CliVersion, Entries, version_line},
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

/// The part of pinned Node's Claude snapshot a version probe settles. Whether the account is signed in, its plan and
/// the CLI update notice are not read, so `authenticated` is left out as Node leaves it when its read cannot finish.
pub(super) async fn claude_snapshot(cli: &str) -> Value {
    let env: Entries<String> = std::env::vars().collect();
    let line = match resolve(cli, &env) {
        Some(path) => version_line(&path, &env).await.ok(),
        None => None,
    };
    match line {
        Some(version) => {
            let metered = env
                .get("CLAUDE_CODE_USE_BEDROCK")
                .is_some_and(|value| value == "1")
                || env
                    .get("ANTHROPIC_API_KEY")
                    .is_some_and(|value| !value.is_empty());
            json!({"state": "available", "version": version, "billing": if metered { "metered" } else { "subscription" }})
        }
        None => {
            json!({"state": "unavailable", "reason": "Claude Code is not installed or did not answer --version"})
        }
    }
}
