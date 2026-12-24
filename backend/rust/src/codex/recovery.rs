//! Rebuilding a conversation from its chat when Codex no longer has the session, and saying so.
use super::core::Failure;
use super::errors;
use super::text::trim;
use regex::Regex;
use std::sync::LazyLock;

/// `recoveryPromptFor` before anything was accepted: the chat replaces the message unless it is the message itself.
pub(super) fn prompt(recovery: Option<&str>, current: &str) -> (String, bool) {
    match recovery.map(trim) {
        Some(replay) if !replay.is_empty() && replay != trim(current) => (replay.to_owned(), true),
        _ => (current.to_owned(), false),
    }
}

static PROVIDER_MISMATCH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"Cannot change this thread's model provider from [^\n\r\u{2028}\u{2029}]+ to [^\n\r\u{2028}\u{2029}]+ on resume")
        .expect("pattern")
});

/// `codexResumeRebuild`: whether a refused resume may be rebuilt from the chat, and whether another app holds the session.
pub(super) fn resume_rebuild(
    failure: &Failure,
    cursor: &str,
    recovery: Option<&str>,
    archived: impl Fn(&str) -> bool,
) -> Option<bool> {
    recovery.filter(|text| !trim(text).is_empty())?;
    let Failure::Rpc { message, error } = failure else {
        return None;
    };
    let busy = errors::thread_busy(message);
    let refused = error["code"] == -32600;
    let rebuild = (refused && *message == format!("no rollout found for thread id {cursor}"))
        || (message.contains(cursor) && archived(message))
        || (refused && error["data"]["type"] == "modelProviderMismatch")
        || PROVIDER_MISMATCH.is_match(message)
        || errors::invalid_encrypted_content(&failure.as_error_value())
        || busy;
    rebuild.then_some(busy)
}

/// `sessionRebuildNotice`.
pub(super) fn notice(busy: bool, dropped: Option<&str>) -> String {
    if busy {
        "Another Codex app has this conversation open, so Codex started again from the chat. It may not remember the results of earlier steps.".into()
    } else if dropped == Some("instruction-overflow") {
        "Codex started a fresh session for this conversation because its instructions had grown too long. Instructions that were already replaced were not carried over.".into()
    } else if dropped == Some("instruction-unsupported") {
        "Codex started a fresh session because this version cannot update instructions in an existing session. Update Codex to keep the session when instructions change.".into()
    } else {
        "Codex lost its place in this conversation, so it started again from the chat. It may not remember the results of earlier steps.".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn rpc(code: i64, message: &str, data: Value) -> Failure {
        Failure::Rpc {
            message: message.to_owned(),
            error: serde_json::json!({"code": code, "message": message, "data": data}),
        }
    }

    #[test]
    fn the_chat_replaces_the_message_only_when_it_says_more() {
        assert_eq!(
            prompt(Some(" earlier\n\nhi "), "hi"),
            ("earlier\n\nhi".into(), true)
        );
        assert_eq!(prompt(Some("hi"), " hi "), (" hi ".into(), false));
        assert_eq!(prompt(None, "hi"), ("hi".into(), false));
        assert_eq!(prompt(Some("  "), "hi"), ("hi".into(), false));
    }

    #[test]
    fn only_the_measured_route_gets_the_larger_instruction_limit() {
        use super::super::instructions::limit;
        assert_eq!(limit(true, Some("openai")), 800_000);
        assert_eq!(limit(false, Some("openai")), 85_000);
        assert_eq!(limit(true, Some("magpie")), 85_000);
        assert_eq!(limit(true, None), 85_000);
    }

    #[test]
    fn only_a_refused_resume_with_a_chat_to_rebuild_from_is_rebuilt() {
        let archived = |message: &str| message.contains("is archived");
        let missing = rpc(-32600, "no rollout found for thread id t1", Value::Null);
        assert_eq!(
            resume_rebuild(&missing, "t1", Some("chat"), archived),
            Some(false)
        );
        assert_eq!(resume_rebuild(&missing, "t1", Some(" "), archived), None);
        assert_eq!(resume_rebuild(&missing, "t2", Some("chat"), archived), None);
        let busy = rpc(
            -32000,
            "thread t1 already has an active writer",
            Value::Null,
        );
        assert_eq!(
            resume_rebuild(&busy, "t1", Some("chat"), archived),
            Some(true)
        );
        let other_provider = rpc(
            -32600,
            "This chat uses custom",
            json!({"type": "modelProviderMismatch"}),
        );
        assert_eq!(
            resume_rebuild(&other_provider, "t1", Some("chat"), archived),
            Some(false)
        );
        assert_eq!(
            resume_rebuild(
                &Failure::Plain("no rollout found for thread id t1".into()),
                "t1",
                Some("chat"),
                archived
            ),
            None
        );
        let other = rpc(-32603, "boom", Value::Null);
        assert_eq!(resume_rebuild(&other, "t1", Some("chat"), archived), None);
    }
}
