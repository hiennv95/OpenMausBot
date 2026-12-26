use super::super::spec::{BASE, Spec, confirmed_mode, select_model, words};

pub(in super::super) const SPEC: Spec = Spec {
    kind: "minimaxCodeAgent",
    name: "MiniMax Code",
    cli: "mcode",
    args: |_| words(&["acp"]),
    steps: |launch, session| {
        let mut steps = select_model("MiniMax Code", launch, session, Some("agent-default"))?;
        // The session opens on `auto`.
        steps.push(confirmed_mode(
            "MiniMax Code",
            session,
            "permissionMode",
            "default",
        ));
        Ok(steps)
    },
    images: true,
    ..BASE
};
