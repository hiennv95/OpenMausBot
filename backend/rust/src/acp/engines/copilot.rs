use super::super::spec::{BASE, McpFile, Spec, select_model, words};

pub(in super::super) const SPEC: Spec = Spec {
    kind: "copilotAgent",
    name: "GitHub Copilot",
    cli: "copilot",
    args: |_| words(&["--acp", "--stdio"]),
    env: |env, host, _| {
        // Security: COPILOT_ALLOW_ALL approves every tool without asking, and a general GitHub token on the server
        // outranks the Copilot login.
        env.retain(|key| {
            let name = key.to_uppercase();
            name != "COPILOT_ALLOW_ALL"
                && (!matches!(name.as_str(), "GH_TOKEN" | "GITHUB_TOKEN")
                    || host
                        .instance_env
                        .iter()
                        .any(|(own, _)| own.eq_ignore_ascii_case(&name)))
        });
        None
    },
    mcp_file: McpFile::Flag,
    steps: |launch, session| {
        let mut steps = select_model("GitHub Copilot", launch, session, None)?;
        // Copilot confirms "auto" by leaving the value unset.
        if launch.turn.model.as_deref() == Some("auto") {
            steps.iter_mut().for_each(|step| step.confirm = None);
        }
        Ok(steps)
    },
    images: true,
    ..BASE
};
