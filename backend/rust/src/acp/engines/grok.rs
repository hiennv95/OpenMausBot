use super::super::spec::{BASE, Spec, Step, words};
use serde_json::{Value, json};

/// Grok 1.0.25 and later 1.0 releases take pictures though they advertise that they don't.
fn takes_pictures_unsaid(init: &Value) -> bool {
    let meta = &init["_meta"];
    meta["grokShell"] == true
        && meta["agentVersion"]
            .as_str()
            .and_then(|version| version.strip_prefix("1.0."))
            .filter(|patch| patch.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|patch| patch.parse::<u64>().ok())
            .is_some_and(|patch| patch >= 25)
}

pub(in super::super) const SPEC: Spec = Spec {
    kind: "grokAgent",
    name: "Grok (SuperGrok)",
    cli: "grok",
    args: |launch| {
        let mut args = words(&["--permission-mode", "default", "agent"]);
        if let Some(model) = launch.turn.model.as_deref() {
            args.extend(words(&["-m", model]));
        }
        if let Some(effort) = launch.turn.effort.as_deref() {
            args.extend(words(&["--reasoning-effort", effort]));
        }
        args.push("stdio".to_owned());
        args
    },
    // A leaked API key switches the subscription to pay-as-you-go.
    env: |env, _, _| {
        env.retain(|key| key != "XAI_API_KEY");
        None
    },
    auth: |offered, _, _| {
        ["cached_token", "grok.com"]
            .into_iter()
            .find(|method| offered.contains(method))
            .map(str::to_owned)
    },
    auth_required: Some(
        "Grok (SuperGrok) is not signed in to your grok.com account — choose Sign in to Grok in engine setup",
    ),
    initialize_meta: Some(|| json!({"clientType": "extension"})),
    cancel_meta: Some(|| json!({"cancelTrigger": "ctrl_c"})),
    load_quiet_ms: Some(2_000),
    steps: |launch, session| {
        let Some(model) = launch.turn.model.as_deref() else {
            return Ok(Vec::new());
        };
        if session.result["models"]["currentModelId"] == model {
            return Ok(Vec::new());
        }
        Ok(vec![Step::new(
            "session/set_model",
            json!({"sessionId": session.id, "modelId": model}),
            format!("Grok rejected model \"{model}\""),
        )])
    },
    images: true,
    unadvertised_images: takes_pictures_unsaid,
    ..BASE
};
