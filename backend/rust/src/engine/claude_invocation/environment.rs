use super::js;
use super::ordered::Entries;
use super::{CLAUDE_AGENT_SDK_VERSION, InvocationError};

pub(super) type Env = Entries<String>;

/// Workspace credentials and app-owned pointers that no engine CLI inherits (`server/credential-env.ts`).
const WORKSPACE_CREDENTIAL_ENV: [&str; 50] = [
    "XAI_API_KEY",
    "MISTRAL_API_KEY",
    "OMB_MINIMAX_API_KEY",
    "CEREBRAS_API_KEY",
    "OMB_GROQ_API_KEY",
    "OMB_GREENFERENCE_API_KEY",
    "OMB_MODELGO_API_KEY",
    "OMB_META_API_KEY",
    "OMB_DEEPSEEK_API_KEY",
    "OMB_ANTHROPIC_API_KEY",
    "OMB_ANTHROPIC_API_URL",
    "OMB_HOSTED_MODEL_TOKEN",
    "OMB_HOSTED_MODELS",
    "OPENAI_COMPAT_API_KEY",
    "OPENAI_COMPAT_URL",
    "OMB_OPENAI_API_KEY",
    "OMB_OPENROUTER_API_KEY",
    "BOX_TOKEN",
    "OMB_BOAT_SIGN_IN",
    "OMB_MCP_SIGN_IN_KEY",
    "OPENCODE_API_KEY",
    "OMB_TTS_KEY",
    "OMB_FISH_AUDIO_API_KEY",
    "OMB_GEMINI_API_KEY",
    "OMB_CARTESIA_API_KEY",
    "OMB_JEV_API_KEY",
    "OMB_OPENROUTER_DECIDER_KEY",
    "OMB_WORKERS_AI_TOKEN",
    "OMB_CUSTOM_DECIDER_KEY",
    "OMB_OPENAI_IMAGE_KEY",
    "OMB_CUSTOM_IMAGE_KEY",
    "OMB_GEMINI_IMAGE_KEY",
    "OMB_OPENAI_LIVE_KEY",
    "OMB_TREG_KEY",
    "OMB_POSTIZ_API_KEY",
    "OMB_HINDSIGHT_API_KEY",
    "COMPOSIO_API_KEY",
    "OMB_COMPOSIO_BROKER_TOKEN",
    "OMB_CLOUD_BOAT_TOKEN",
    "OMB_CLOUD_VOICE_TOKEN",
    "OMB_CLOUD_DECIDER_TOKEN",
    "OMB_CLOUD_AI_TOKEN",
    "OMB_CLOUD_X_TOKEN",
    "OMB_CLOUD_HOSTING_TOKEN",
    "OMB_CLOUD_CONNECTED_APPS_GRANT",
    "OMB_BROWSER_CONNECTION",
    "OMB_USER_DATA",
    "OMB_BOAT_API",
    "OMB_LICENSE_KEY",
    "OMB_INSTALLATION_CREDENTIAL",
];

/// Keys a provider CLI may read as its billing identity (`server/credential-env.ts`).
#[cfg(unix)]
const PROVIDER_CREDENTIAL_ENV: [&str; 21] = [
    "CLINE_API_KEY",
    "ANTHROPIC_API_KEY",
    "FACTORY_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "KIMI_API_KEY",
    "MOONSHOT_API_KEY",
    "MINIMAX_API_KEY",
    "OPENAI_API_KEY",
    "OPENCODE_API_KEY",
    "XAI_API_KEY",
    "MISTRAL_API_KEY",
    "CEREBRAS_API_KEY",
    "GROQ_API_KEY",
    "GREENFERENCE_API_KEY",
    "MODELGO_API_KEY",
    "META_API_KEY",
    "DEEPSEEK_API_KEY",
    "CURSOR_API_KEY",
    "CURSOR_AUTH_TOKEN",
    "QODER_PERSONAL_ACCESS_TOKEN",
];

const CONTROL_PLANE_ENV_PREFIX: &str = "OMB_CLOUD_";

/// Deletes every spelling of each name: a copied Windows environment keeps a variable's own casing.
pub fn strip_names(env: &mut Env, names: &[&str]) {
    env.retain(|key| {
        let upper = key.to_uppercase();
        !names.contains(&upper.as_str())
    });
}

pub fn strip_workspace_credentials(env: &mut Env) {
    strip_names(env, &WORKSPACE_CREDENTIAL_ENV);
    env.retain(|key| !key.to_uppercase().starts_with(CONTROL_PLANE_ENV_PREFIX));
}

/// Security: removes the workspace's credentials and every inherited provider key, for an engine that signs in on its own.
#[cfg(unix)]
pub fn strip_credentials(env: &mut Env) {
    strip_workspace_credentials(env);
    strip_names(env, &PROVIDER_CREDENTIAL_ENV);
}

/// `claudeEnvironment` for an instance with no saved environment, config folder, endpoint or team homes, over the
/// server's environment as the Agent SDK 0.3.321 leaves it once loaded and queried: it sets these two on `process.env`.
pub(super) fn claude_environment(
    host_env: &Env,
    augmented_path: &str,
) -> Result<Env, InvocationError> {
    let mut env = Env::default();
    env.set("BASH_MAX_TIMEOUT_MS", "86400000".to_owned());
    for (key, value) in host_env.iter() {
        env.set(key, value.clone());
    }
    env.set("NoDefaultCurrentDirectoryInExePath", "1".to_owned());
    env.set(
        "CLAUDE_AGENT_SDK_VERSION",
        CLAUDE_AGENT_SDK_VERSION.to_owned(),
    );
    env.set("PATH", augmented_path.to_owned());
    env.set("NPM_CONFIG_LOGLEVEL", "error".to_owned());
    if env
        .get("CLAUDE_CONFIG_DIR")
        .is_some_and(|dir| !dir.is_empty())
    {
        return Err(InvocationError::Unsupported(
            "CLAUDE_CONFIG_DIR in the server environment",
        ));
    }
    env.remove("CLAUDECODE");
    env.remove("CLAUDE_CODE_ENTRYPOINT");
    env.set("CLAUDE_CODE_DISABLE_TERMINAL_TITLE", "1".to_owned());
    strip_workspace_credentials(&mut env);
    strip_names(&mut env, &["ANTHROPIC_API_KEY"]);
    Ok(env)
}

fn truthy_setting(value: Option<&String>) -> bool {
    value
        .is_some_and(|value| matches!(js::trim(&value.to_lowercase()), "1" | "true" | "yes" | "on"))
}

/// What the Agent SDK 0.3.321 query and its process transport add to the environment they are given.
pub(super) fn with_sdk_environment(env: &mut Env) {
    if env
        .get("CLAUDE_CODE_ENTRYPOINT")
        .is_none_or(String::is_empty)
    {
        env.set("CLAUDE_CODE_ENTRYPOINT", "sdk-ts".to_owned());
    }
    if env
        .get("CLAUDE_AGENT_SDK_VERSION")
        .is_none_or(String::is_empty)
    {
        env.set(
            "CLAUDE_AGENT_SDK_VERSION",
            CLAUDE_AGENT_SDK_VERSION.to_owned(),
        );
    }
    if !env
        .keys()
        .any(|key| key.to_uppercase() == "CLAUDE_CODE_SDK_READS_SESSION_STATE")
    {
        env.set("CLAUDE_CODE_SDK_READS_SESSION_STATE", "1".to_owned());
    }
    env.remove("NODE_OPTIONS");
    if truthy_setting(env.get("DEBUG_CLAUDE_AGENT_SDK")) {
        env.set("DEBUG", "1".to_owned());
    } else {
        env.remove("DEBUG");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_engine_inherits_no_credential_pinned_node_strips() {
        let source =
            std::fs::read_to_string(crate::test_upstream::root().join("server/credential-env.ts"))
                .unwrap();
        let mut names = Vec::new();
        for list in ["WORKSPACE_CREDENTIAL_ENV = [", "CONTROL_PLANE_ENV = ["] {
            let (_, rest) = source.split_once(list).expect("pinned credential list");
            let (body, _) = rest.split_once("] as const").unwrap();
            names.extend(body.lines().flat_map(|line| {
                let line = line.split("//").next().unwrap();
                line.split('"').skip(1).step_by(2)
            }));
        }
        assert!(names.len() > 40, "{names:?}");
        let mut host = Env::default();
        for &name in &names {
            host.set(name, "secret".to_owned());
        }
        let env = claude_environment(&host, "/usr/bin").unwrap();
        let kept: Vec<_> = names
            .iter()
            .filter(|name| env.get(name).is_some())
            .collect();
        assert!(kept.is_empty(), "{kept:?}");
    }
}
