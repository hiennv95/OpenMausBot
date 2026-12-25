use super::super::spec::{BASE, Spec, select_model};

pub(in super::super) const SPEC: Spec = Spec {
    kind: "customAcp",
    name: "Custom agent",
    asks: false,
    steps: |launch, session| select_model("Custom agent", launch, session, Some("agent-default")),
    ..BASE
};
