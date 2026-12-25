use super::super::spec::{BASE, Spec, select_model, words};

pub(in super::super) const SPEC: Spec = Spec {
    kind: "qwenAgent",
    name: "Qwen",
    cli: "qwen",
    args: |_| words(&["--acp", "--approval-mode", "default"]),
    env: |env, _, _| {
        if env.get("QWEN_DEBUG_LOG_FILE").is_none() {
            env.set("QWEN_DEBUG_LOG_FILE", "1".to_owned());
        }
        None
    },
    steps: |launch, session| select_model("Qwen", launch, session, None),
    ..BASE
};
