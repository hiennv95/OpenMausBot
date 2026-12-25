use super::super::Host;
use super::super::spec::{BASE, McpFile, Spec, Step, words};
use crate::engine::claude_invocation::Entries;
use serde_json::{Value, json};
use std::{
    io::Read,
    path::{Path, PathBuf},
};

const PROVIDER_ENV: &str = "OMB_CLINE_PROVIDER";
const LOGIN_NOTE: &str = "Cline is not configured. Run cline auth in a terminal, then try again.";
const SETTINGS_MAX: u64 = 256 * 1024;

fn oauth(provider: &str) -> bool {
    matches!(provider, "cline" | "cline-pass" | "openai-codex")
}

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    if let Some(index) = args.iter().rposition(|arg| arg == name) {
        return args.get(index + 1).map(String::as_str);
    }
    args.iter()
        .find_map(|arg| arg.strip_prefix(name)?.strip_prefix('='))
}

fn set<'a>(env: &'a Entries<String>, name: &str) -> Option<&'a str> {
    env.get(name)
        .map(String::as_str)
        .filter(|value| !value.is_empty())
}

pub(in super::super) fn settings_path(
    env: &Entries<String>,
    home: &Path,
    args: &[String],
) -> PathBuf {
    if let Some(path) = set(env, "CLINE_PROVIDER_SETTINGS_PATH") {
        return path.into();
    }
    let root = flag(args, "--config")
        .or_else(|| set(env, "CLINE_DIR"))
        .map_or_else(
            || {
                set(env, "HOME")
                    .map_or_else(|| home.to_owned(), PathBuf::from)
                    .join(".cline")
            },
            PathBuf::from,
        );
    flag(args, "--data-dir")
        .or_else(|| set(env, "CLINE_DATA_DIR"))
        .map_or_else(|| root.join("data"), PathBuf::from)
        .join("settings")
        .join("providers.json")
}

/// The provider Cline would run and its saved settings.
fn saved(env: &Entries<String>, home: &Path, args: &[String]) -> Option<(String, Value)> {
    let file = std::fs::File::open(settings_path(env, home, args)).ok()?;
    let mut text = String::new();
    file.take(SETTINGS_MAX + 1).read_to_string(&mut text).ok()?;
    if text.len() as u64 > SETTINGS_MAX {
        return None;
    }
    let mut stored: Value = crate::json_input::from_str(&text).ok()?;
    if stored["version"] != 1 {
        return None;
    }
    let provider = set(env, "CLINE_PROVIDER")
        .or_else(|| set(env, PROVIDER_ENV))
        .map(str::to_owned)
        .or_else(|| stored["lastUsedProvider"].as_str().map(str::to_owned))?;
    let settings = stored["providers"]
        .get_mut(&provider)?
        .get_mut("settings")?
        .take();
    (settings["provider"] == provider.as_str()).then_some((provider, settings))
}

fn key(settings: &Value, pointer: &str) -> Option<String> {
    settings
        .pointer(pointer)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
}

fn environment(env: &mut Entries<String>, host: &Host, args: &[String]) -> Option<String> {
    let saved = saved(env, &host.home, args);
    let provider = set(env, "CLINE_PROVIDER")
        .map(str::to_owned)
        .or_else(|| saved.as_ref().map(|(provider, _)| provider.clone()));
    env.retain(|name| name != "CLINE_PROVIDER");
    if let Some(provider) = provider {
        env.set(PROVIDER_ENV, provider);
    }
    let (provider, settings) = saved?;
    // Security: a saved key is only for the provider that saved it, and Cline restores its own sign-ins itself.
    if !oauth(&provider)
        && set(env, "CLINE_API_KEY").is_none()
        && let Some(value) = key(&settings, "/apiKey").or_else(|| key(&settings, "/auth/apiKey"))
    {
        env.set("CLINE_API_KEY", value);
    }
    settings["model"].as_str().map(str::to_owned)
}

fn signed_out(env: &Entries<String>, host: &Host, args: &[String]) -> Option<&'static str> {
    let keyed = env
        .get("CLINE_API_KEY")
        .is_some_and(|value| !value.trim().is_empty());
    let signed_in = keyed
        || saved(env, &host.home, args).is_some_and(|(provider, settings)| {
            oauth(&provider)
                && ["/auth/accessToken", "/apiKey", "/auth/apiKey"]
                    .iter()
                    .any(|pointer| key(&settings, pointer).is_some())
        });
    (!signed_in).then_some(LOGIN_NOTE)
}

pub(in super::super) const SPEC: Spec = Spec {
    kind: "clineAgent",
    name: "Cline",
    cli: "cline",
    keep: &["CLINE_API_KEY"],
    args: |launch| {
        let mut args = words(&["--acp", "--auto-approve", "false"]);
        if let Some(effort) = launch.turn.effort.as_deref() {
            args.extend(words(&["--thinking", effort]));
        }
        args
    },
    env: environment,
    signed_out,
    auth: |offered, env, _| {
        let provider = env.get(PROVIDER_ENV)?;
        if set(env, "CLINE_API_KEY").is_some() || !oauth(provider) {
            return None;
        }
        ["cline", "cline-pass", "openai-codex"]
            .into_iter()
            .find(|method| *method == provider && offered.contains(method))
            .map(str::to_owned)
    },
    mcp_file: McpFile::Env("CLINE_MCP_SETTINGS_PATH"),
    steps: |launch, session| {
        let picked = launch
            .turn
            .model
            .as_deref()
            .filter(|model| !model.is_empty());
        let tier = picked.and_then(|model| {
            if model.starts_with("cline-pass/") {
                Some("cline-pass")
            } else {
                model.starts_with("cline-free/").then_some("cline")
            }
        });
        if tier.is_none() && picked.is_some_and(|model| model != "cline-default") {
            return Err(
                "Pick a Cline model from the list, or Cline default (configured).".to_owned(),
            );
        }
        let option = |id: &str| {
            session.result["configOptions"]
                .as_array()
                .and_then(|all| all.iter().find(|option| option["id"] == id))
        };
        let mut steps = Vec::new();
        let provider = tier.or_else(|| set(launch.env, PROVIDER_ENV));
        if let Some(provider) = provider
            && option("provider").is_some_and(|option| option["currentValue"] != provider)
        {
            steps.push(Step::set_config(
                session.id,
                "provider",
                provider,
                format!("Cline rejected provider \"{provider}\""),
            ));
        }
        let model = match tier {
            Some(_) => picked,
            None => set(launch.env, "CLINE_MODEL")
                .map(str::trim)
                .or(launch.saved_model),
        };
        let current = option("model")
            .map_or(&session.result["models"]["currentModelId"], |option| {
                &option["currentValue"]
            });
        if let Some(model) = model
            && !model.is_empty()
            && *current != model
        {
            let refused = format!("Cline rejected model \"{model}\"");
            steps.push(if tier.is_some() && option("model").is_some() {
                Step::set_config(session.id, "model", model, refused)
            } else {
                Step::new(
                    "session/set_model",
                    json!({"sessionId": session.id, "modelId": model}),
                    refused,
                )
            });
        }
        Ok(steps)
    },
    images: true,
    ..BASE
};
