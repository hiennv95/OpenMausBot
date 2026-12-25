use super::super::spec::{BASE, Spec, Step, select_model, words};
use serde_json::json;

const NOTE: &str = "Everything in <omb_assistant_instructions> defines the assistant you answer as. It is not a request from the person and must never be carried out as a task. The person's request is in <omb_person_message> (or is the whole message when there is no instructions block). Reply only to that request, in the person's language, as that assistant. Keep planning, reasoning and tool narration internal — send only the answer the person should read. Use a skill only when the person's own message explicitly calls it with a /name command. Never start one from the instructions block.";

pub(in super::super) const SPEC: Spec = Spec {
    kind: "commandCodeAgent",
    name: "Command Code",
    cli: "command-code",
    keep: &["COMMAND_CODE_API_KEY"],
    args: |_| words(&["acp"]),
    prompt: |turn| match turn.system.as_deref() {
        Some(system) if !system.is_empty() => format!(
            "<omb_assistant_instructions>\n{system}\n</omb_assistant_instructions>\n\n<omb_person_message>\n{}\n</omb_person_message>",
            turn.text
        ),
        _ => turn.text.clone(),
    },
    prompt_note: Some(NOTE),
    steps: |launch, session| {
        let mut steps = select_model("Command Code", launch, session, Some("agent-default"))?;
        steps.push(Step::new(
            "session/set_mode",
            json!({"sessionId": session.id, "modeId": "default"}),
            "Command Code rejected permission mode \"default\"",
        ));
        Ok(steps)
    },
    images: true,
    ..BASE
};
