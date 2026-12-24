use super::text::trim;
use crate::engine::claude_invocation::{Entries, strip_names, strip_workspace_credentials};
use serde_json::{Value, json};

const OFFICIAL_PROVIDER: &str = "openai";
/// Providers Codex itself knows: any other `provider::model` id makes Node add local-host settings read from the machine.
const RESERVED_PROVIDERS: [&str; 3] = ["openai", "ollama", "lmstudio"];

pub(super) struct Selection {
    pub model: Option<String>,
    pub provider: Option<String>,
    pub service_tier: Option<String>,
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// `/^[\w][\w./:+-]*$/`.
fn model_id(id: &str) -> bool {
    let mut chars = id.chars();
    chars.next().is_some_and(is_word)
        && chars.all(|c| is_word(c) || matches!(c, '.' | '/' | ':' | '+' | '-'))
}

/// `codexTierOf`: an official row on a service tier, `gpt-5.5+priority`.
fn tier_of(id: &str) -> Option<(&str, &str)> {
    if id.contains("::") || !model_id(id) {
        return None;
    }
    let plus = id.rfind('+')?;
    let (model, tier) = (&id[..plus], &id[plus + 1..]);
    let mut chars = tier.chars();
    let named = chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
    (!model.is_empty() && named).then_some((model, tier))
}

pub(super) fn decode_selection(id: Option<&str>) -> Selection {
    let none = |model: Option<String>| Selection {
        model,
        provider: None,
        service_tier: None,
    };
    let Some(id) = id.filter(|id| !id.is_empty()) else {
        return none(None);
    };
    if let Some(at) = id.find("::").filter(|at| *at > 0) {
        return Selection {
            model: Some(id[at + 2..].to_owned()),
            provider: Some(id[..at].to_owned()),
            service_tier: None,
        };
    }
    if !model_id(id) {
        return none(Some(id.to_owned()));
    }
    let official = |model: &str, tier: &str| Selection {
        model: Some(model.to_owned()),
        provider: Some(OFFICIAL_PROVIDER.to_owned()),
        service_tier: Some(tier.to_owned()),
    };
    match tier_of(id) {
        Some((model, tier)) => official(model, tier),
        None => official(id, "default"),
    }
}

/// The `-c` pair that starts Codex on the model's provider.
pub(super) fn selected_provider_args(model: Option<&str>) -> Result<Vec<String>, String> {
    let Some(provider) = decode_selection(model).provider else {
        return Ok(Vec::new());
    };
    if !RESERVED_PROVIDERS.contains(&provider.as_str()) {
        return Err(format!(
            "The model's provider {provider:?} needs Codex's local-provider settings, which this driver does not write yet."
        ));
    }
    Ok(vec![
        "-c".into(),
        format!("model_provider={}", Value::String(provider)),
    ])
}

pub(super) fn tool_surface_args() -> Vec<String> {
    let plugins = r#"plugins={ "browser@openai-bundled" = { enabled = false }, "computer-use@openai-bundled" = { enabled = false }, "unified-computer-use@openai-bundled" = { enabled = false } }"#;
    [
        "features.browser_use=false",
        "features.browser_use_external=false",
        "features.computer_use=false",
        "features.plugins=false",
        "features.apps=false",
        plugins,
        "tools.update_plan.enabled=true",
    ]
    .into_iter()
    .flat_map(|setting| ["-c".to_owned(), setting.to_owned()])
    .collect()
}

pub(super) fn turn_config_args(no_engine_images: bool, skills: Vec<String>) -> Vec<String> {
    let mut args = Vec::new();
    if no_engine_images {
        args.extend([
            "-c".to_owned(),
            "features.image_generation=false".to_owned(),
        ]);
    }
    args.extend(skills);
    args
}

/// A CLI setting that carries arguments of its own is refused: Codex drops root-level `-c` once the subcommand has its own
/// (openai/codex#39012), which Node works around by moving them, and this driver does not.
pub(super) fn check_cli(cli: &str) -> Result<(), String> {
    let trimmed = trim(cli);
    if trimmed.contains(char::is_whitespace) && !std::path::Path::new(trimmed).exists() {
        return Err(format!(
            "The Codex CLI setting {cli:?} carries arguments, which this driver does not split yet."
        ));
    }
    Ok(())
}

/// What a Codex process inherits: the server's environment, the instance's own, then the driver's settings.
pub(super) fn child_env(
    host: &Entries<String>,
    instance: &Entries<String>,
    augmented_path: &str,
    engine_tag: Option<&str>,
) -> Entries<String> {
    let mut env = Entries::default();
    for source in [host, instance] {
        for (key, value) in source.iter() {
            env.set(key, value.clone());
        }
    }
    env.set("PATH", augmented_path.to_owned());
    env.set("NPM_CONFIG_LOGLEVEL", "error".to_owned());
    strip_names(&mut env, &["OPENAI_API_KEY"]);
    strip_workspace_credentials(&mut env);
    env.remove("OPENMAUSBOT_CHATGPT_TOKEN");
    env.remove("OPENMAUSBOT_CODEX_API_KEY");
    if let Some(tag) = engine_tag {
        env.set("OMB_ENGINE_TAG", tag.to_owned());
    }
    env
}

#[derive(Clone)]
pub(super) struct Approval {
    pub thread: Value,
    pub turn: Value,
}

/// Codex keeps these on its native thread, so they ride start, resume and every turn.
pub(super) fn named_approval(mode: &str) -> Result<Approval, String> {
    Ok(match mode {
        "full" => Approval {
            thread: json!({"approvalPolicy": "never", "approvalsReviewer": "user", "sandbox": "danger-full-access"}),
            turn: json!({"approvalPolicy": "never", "approvalsReviewer": "user", "sandboxPolicy": {"type": "dangerFullAccess"}}),
        },
        "custom" => return Err("The Custom approval level reads Codex's own configuration, which this driver does not do yet.".into()),
        other => {
            let reviewer = if other == "auto" { "auto_review" } else { "user" };
            Approval {
                thread: json!({"approvalPolicy": "on-request", "approvalsReviewer": reviewer, "sandbox": "workspace-write"}),
                turn: json!({"approvalPolicy": "on-request", "approvalsReviewer": reviewer, "sandboxPolicy": {"type": "workspaceWrite"}}),
            }
        }
    })
}

fn sandbox_rank(kind: &str) -> Option<usize> {
    ["readOnly", "workspaceWrite", "dangerFullAccess"]
        .iter()
        .position(|name| *name == kind)
}

/// Codex may resolve a stricter sandbox than asked, never a looser or unknown one.
pub(super) fn with_resolved_sandbox(
    mut approval: Approval,
    session: &Value,
) -> Result<Approval, String> {
    let Some(requested) = approval.turn["sandboxPolicy"].as_object() else {
        return Ok(approval);
    };
    let requested = requested
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let Some(sandbox) = session["sandbox"]
        .as_object()
        .filter(|s| s.get("type").is_some_and(Value::is_string))
    else {
        return Err("Codex did not return its resolved sandbox policy. Update Codex, then retry; the turn was not started because its permissions could not be verified.".into());
    };
    let resolved = sandbox["type"].as_str().unwrap_or_default();
    let allowed = resolved == requested
        || sandbox_rank(resolved)
            .zip(sandbox_rank(&requested))
            .is_some_and(|(got, asked)| got < asked);
    if !allowed {
        return Err(
            "Codex did not apply the requested sandbox mode; cannot safely start the turn.".into(),
        );
    }
    approval.turn["sandboxPolicy"] = Value::Object(sandbox.clone());
    Ok(approval)
}
