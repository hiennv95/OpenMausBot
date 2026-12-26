use super::super::spec::{BASE, Spec, confirmed_mode, select_model, words};

pub(in super::super) const SPEC: Spec = Spec {
    kind: "qoderAgent",
    name: "Qoder",
    cli: "qodercli",
    keep: &["QODER_PERSONAL_ACCESS_TOKEN"],
    args: |_| words(&["--acp"]),
    steps: |launch, session| {
        let mut steps = select_model("Qoder", launch, session, Some("agent-default"))?;
        steps.push(confirmed_mode("Qoder", session, "mode", "default"));
        Ok(steps)
    },
    images: true,
    ..BASE
};
