use super::super::spec::{BASE, Spec, Step, words};
use serde_json::json;

const HINT: &str = ". Check that `droid` is current (0.196.0+ supports it) and that this account can use that value.";

pub(in super::super) const SPEC: Spec = Spec {
    kind: "droidAgent",
    name: "Droid",
    cli: "droid",
    keep: &["FACTORY_API_KEY"],
    args: |_| words(&["exec", "-o", "acp"]),
    steps: |launch, session| {
        let mut mode = Step::new(
            "session/set_mode",
            json!({"sessionId": session.id, "modeId": "normal"}),
            "Droid rejected autonomy mode \"normal\" via session/set_mode",
        );
        mode.hint = HINT;
        let model = launch.turn.model.as_deref().unwrap_or("claude-opus-5");
        let what = |method| format!("Droid rejected model \"{model}\" via {method}");
        let has_option = session.result["configOptions"]
            .as_array()
            .is_some_and(|options| options.iter().any(|option| option["id"] == "model"));
        let mut set = if has_option {
            let refused = what("session/set_config_option");
            Step::set_config(session.id, "model", model, refused)
        } else {
            Step::new(
                "session/set_model",
                json!({"sessionId": session.id, "modelId": model}),
                what("session/set_model"),
            )
        };
        set.hint = HINT;
        Ok(vec![mode, set])
    },
    ..BASE
};
