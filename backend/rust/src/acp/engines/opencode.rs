use super::super::spec::{BASE, Spec, select_model, words};

pub(in super::super) const SPEC: Spec = Spec {
    kind: "opencodeGo",
    name: "OpenCode",
    cli: "opencode",
    keep: &["OPENCODE_API_KEY"],
    asks: false,
    args: |_| words(&["acp"]),
    env: |env, host, _| {
        env.retain(|key| {
            !key.ends_with("_API_KEY")
                || key == "OPENCODE_API_KEY"
                || host.instance_env.iter().any(|(own, _)| own == key)
        });
        env.set("OPENCODE_DISABLE_CLAUDE_CODE_PROMPT", "1".to_owned());
        env.set("OPENCODE_DISABLE_PROJECT_CONFIG", "1".to_owned());
        None
    },
    steps: |launch, session| select_model("OpenCode", launch, session, None),
    ..BASE
};
