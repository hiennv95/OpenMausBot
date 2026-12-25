use super::super::spec::{BASE, Spec, Step, ask_mode, select_model, words};
use serde_json::json;

pub(in super::super) const SPEC: Spec = Spec {
    kind: "kimiAgent",
    name: "Kimi",
    cli: "kimi",
    args: |launch| match launch.turn.model.as_deref() {
        Some(model) => words(&["-m", model, "acp"]),
        None => words(&["acp"]),
    },
    env: |env, _, _| {
        env.retain(|key| {
            !matches!(
                key,
                "MOONSHOT_API_KEY"
                    | "KIMI_API_KEY"
                    | "KIMI_MODEL_NAME"
                    | "KIMI_MODEL_API_KEY"
                    | "KIMI_MODEL_BASE_URL"
                    | "KIMI_MODEL_PROVIDER_TYPE"
                    | "KIMI_MODEL_DISPLAY_NAME"
            )
        });
        None
    },
    steps: |launch, session| {
        let mut steps = select_model("Kimi", launch, session, None)?;
        let mode = ask_mode(session.result).unwrap_or_else(|| "default".to_owned());
        // Security: a Kimi that cannot take the mode keeps its own, which may run commands without asking.
        steps.push(Step::new(
            "session/set_mode",
            json!({"sessionId": session.id, "modeId": mode}),
            format!("Kimi rejected mode \"{mode}\" via session/set_mode"),
        ));
        Ok(steps)
    },
    ..BASE
};
