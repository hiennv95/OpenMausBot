use super::super::spec::{BASE, Spec, confirmed_mode, select_model, words};
use serde_json::{Value, json};

fn key(env: &crate::engine::claude_invocation::Entries<String>) -> Option<&str> {
    env.get("WINDSURF_API_KEY")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
}

/// Devin names a command only in its own `_meta`, without a title or kind.
fn command_of(mut params: Value) -> Value {
    let call = &params["toolCall"];
    let command = call["_meta"]["cognition.ai/editableCommand"]
        .as_str()
        .filter(|command| !command.is_empty() && call["rawInput"]["command"].is_null())
        .map(str::to_owned);
    if let Some(command) = command {
        let call = &mut params["toolCall"];
        if call["kind"].is_null() {
            call["kind"] = json!("execute");
        }
        if call["title"].is_null() {
            call["title"] = json!(command);
        }
        if !call["rawInput"].is_object() {
            call["rawInput"] = json!({});
        }
        call["rawInput"]["command"] = json!(command);
    }
    params
}

pub(in super::super) const SPEC: Spec = Spec {
    kind: "devinAgent",
    name: "Devin",
    cli: "devin",
    keep: &["WINDSURF_API_KEY"],
    args: |_| words(&["acp"]),
    auth: |offered, env, _| {
        key(env)?;
        offered
            .iter()
            .find(|method| method.starts_with("devin-"))
            .map(|method| (*method).to_owned())
    },
    auth_meta: |env| key(env).map(|key| json!({"api_key": key})),
    permission: command_of,
    steps: |launch, session| {
        let mut steps = select_model("Devin", launch, session, Some("agent-default"))?;
        steps.push(confirmed_mode("Devin", session, "mode", "accept-edits"));
        Ok(steps)
    },
    images: true,
    ..BASE
};
