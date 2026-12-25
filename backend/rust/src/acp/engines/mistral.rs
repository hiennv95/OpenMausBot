use super::super::spec::{BASE, Spec, Step, select_model};
use serde_json::json;

pub(in super::super) const SPEC: Spec = Spec {
    kind: "mistralVibeAgent",
    name: "Mistral (Vibe)",
    cli: "vibe-acp",
    keep: &["MISTRAL_API_KEY"],
    steps: |launch, session| {
        // Vibe opens in config.toml's `default_agent`, which may write or run without asking, and answers set_mode
        // for a mode it does not offer with success.
        if let Some(modes) = session.result["modes"]["availableModes"].as_array()
            && !modes.iter().any(|mode| mode["id"] == "ask")
        {
            return Err("Mistral Vibe does not offer its \"ask\" mode; enable the \"ask\" agent in Vibe's config.toml".to_owned());
        }
        let mut steps = select_model("Mistral Vibe", launch, session, Some("agent-default"))?;
        let mut mode = Step::new(
            "session/set_mode",
            json!({"sessionId": session.id, "modeId": "ask"}),
            "Mistral Vibe rejected mode \"ask\" via session/set_mode",
        );
        mode.ignore = &[-32601];
        steps.push(mode);
        Ok(steps)
    },
    ..BASE
};
