use super::super::spec::{BASE, Spec, Step, select_model, words};
use serde_json::json;

pub(in super::super) const SPEC: Spec = Spec {
    kind: "kiroAgent",
    name: "Kiro",
    cli: "kiro-cli",
    keep: &["KIRO_API_KEY"],
    args: |_| words(&["acp", "--agent-engine=v3", "--auth-method=cli"]),
    capabilities_meta: Some(|| json!({"kiro": {"hooks": {"enabled": true, "v2": true}}})),
    auth: |offered, _, _| {
        ["aws-builder-id", "aws-iam-identity-center", "kiro-login"]
            .into_iter()
            .find(|method| offered.contains(method))
            .map(str::to_owned)
    },
    hidden_tool: Some("fetch_cloud_config"),
    steps: |launch, session| {
        let mut steps = select_model("Kiro", launch, session, Some("agent-default"))?;
        steps.push(Step::set_config(
            session.id,
            "autopilot",
            "off",
            "Kiro rejected permission mode \"off\"".to_owned(),
        ));
        Ok(steps)
    },
    ..BASE
};
