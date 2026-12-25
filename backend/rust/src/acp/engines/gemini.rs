use super::super::spec::{BASE, Spec, words};

pub(in super::super) const SPEC: Spec = Spec {
    kind: "geminiAgent",
    name: "Gemini",
    cli: "gemini",
    keep: &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
    args: |launch| {
        let mut args = words(&["--acp"]);
        if let Some(model) = launch.turn.model.as_deref() {
            args.extend(words(&["-m", model]));
        }
        args
    },
    auth: |offered, env, home| {
        let set = |name| env.get(name).is_some_and(|value| !value.is_empty());
        let wanted = if set("GEMINI_API_KEY") {
            "gemini-api-key"
        } else if set("GOOGLE_API_KEY") {
            "vertex-ai"
        } else if home.join(".gemini").join("oauth_creds.json").exists() {
            "oauth-personal"
        } else {
            return None;
        };
        offered.contains(&wanted).then(|| wanted.to_owned())
    },
    ..BASE
};
