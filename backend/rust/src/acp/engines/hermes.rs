use super::super::spec::{BASE, Spec, Step, ask_mode, words};
use serde_json::{Value, json};

/// Security: hermes-agent's ask about a tool of an MCP server it marks untrusted arrives as a shell call whose title
/// is the message; it is shown as the tool it is about.
fn trust_ask(params: Value) -> Value {
    let call = &params["toolCall"];
    let rememberable = params["options"]
        .as_array()
        .is_some_and(|all| all.iter().any(|option| option["kind"] == "allow_always"));
    let asked = call["rawInput"]["description"]
        .as_str()
        .filter(|_| call["kind"] == "execute" && rememberable)
        .and_then(|text| {
            let rest = text.strip_prefix("Server '")?;
            let (server, rest) =
                rest.split_once("' is configured 'trust: untrusted'. Approve to run '")?;
            let tool =
                rest.strip_suffix("' once, for this session, or always, or deny to block it.")?;
            let word = |text: &str, dot: bool| {
                !text.is_empty()
                    && !text.contains("__")
                    && text.chars().all(|c| {
                        c.is_ascii_alphanumeric() || c == '_' || c == '-' || dot && c == '.'
                    })
            };
            (word(server, false) && word(tool, true)).then(|| format!("mcp__{server}__{tool}"))
        });
    let mut params = params;
    if let Some(title) = asked {
        params["toolCall"]["kind"] = json!("other");
        params["toolCall"]["title"] = json!(title);
    }
    params
}

fn provider_model(model: &str) -> bool {
    model.split_once(':').is_some_and(|(provider, id)| {
        !provider.is_empty()
            && !id.is_empty()
            && provider
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-".contains(c))
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_./:+@[]-".contains(c))
    })
}

pub(in super::super) const SPEC: Spec = Spec {
    kind: "hermesAgent",
    name: "Hermes",
    cli: "hermes",
    args: |_| words(&["acp"]),
    env: |env, _, _| {
        env.retain(|key| key != "OPENAI_API_KEY" && key != "OPENROUTER_API_KEY");
        None
    },
    guard_mode: true,
    permission: trust_ask,
    steps: |launch, session| {
        let mode = ask_mode(session.result)
            .ok_or("Hermes did not advertise an ACP mode for approval level \"ask\"")?;
        let mut steps = Vec::new();
        if session.result["modes"]["currentModeId"] != mode.as_str() {
            steps.push(Step::new(
                "session/set_mode",
                json!({"sessionId": session.id, "modeId": mode}),
                format!("Hermes rejected mode \"{mode}\""),
            ));
        }
        let model = launch.turn.model.as_deref().unwrap_or_default().trim();
        if provider_model(model) {
            steps.push(Step::new(
                "session/set_model",
                json!({"sessionId": session.id, "modelId": model}),
                format!("Hermes rejected model \"{model}\""),
            ));
        }
        let effort = launch.turn.effort.as_deref().unwrap_or("default");
        let mut set = Step::set_config(
            session.id,
            "reasoning_effort",
            effort,
            format!("Hermes rejected effort \"{effort}\""),
        );
        set.ignore = &[-32601, -32602];
        steps.push(set);
        Ok(steps)
    },
    ..BASE
};
