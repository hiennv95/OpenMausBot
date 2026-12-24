use super::{Config, Turn, args, errors, replay_output};
use errors::Route;
use serde_json::{Value, json};

fn lines(messages: &[Value]) -> String {
    messages
        .iter()
        .map(|message| format!("{message}\n"))
        .collect()
}

#[test]
fn a_permission_request_is_opened_and_never_answered_by_the_driver() {
    let (events, writes) = replay_output(
        &lines(&[
            json!({"jsonrpc": "2.0", "id": 100, "method": "execCommandApproval", "params": {"command": "rm -rf scratch"}}),
        ]),
        true,
    );
    assert!(events.iter().any(|event| event["type"] == "request.opened"));
    assert!(
        writes.is_empty(),
        "nothing is written before the caller answers: {writes:?}"
    );
}

#[test]
fn a_request_the_driver_does_not_know_fails_closed() {
    let (events, writes) = replay_output(
        &lines(&[
            json!({"jsonrpc": "2.0", "id": 7, "method": "item/surprise/request", "params": {}}),
        ]),
        true,
    );
    assert!(events.iter().all(|event| event["type"] != "request.opened"));
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0]["id"], 7);
    assert_eq!(writes[0]["error"]["code"], -32601);
    assert!(writes[0].get("result").is_none());
}

#[test]
fn a_finished_turn_reports_its_text_and_usage() {
    let (events, _) = replay_output(
        &lines(&[
            json!({"method": "item/completed", "params": {"threadId": "thread", "turnId": "turn", "item": {"id": "m1", "type": "agentMessage", "text": "done"}}}),
            json!({"method": "thread/tokenUsage/updated", "params": {"threadId": "thread", "turnId": "turn", "tokenUsage": {"total": {"inputTokens": 7, "cachedInputTokens": 4, "outputTokens": 3}}}}),
            json!({"method": "turn/completed", "params": {"threadId": "thread", "turn": {"id": "turn", "status": "completed"}}}),
        ]),
        true,
    );
    let kinds: Vec<_> = events
        .iter()
        .map(|event| event["type"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        kinds,
        [
            "content.delta",
            "item.completed",
            "thread.token-usage.updated"
        ]
    );
    assert_eq!(events[1]["itemType"], "assistant_text");
}

#[test]
fn lines_that_are_not_messages_are_ignored() {
    let (events, writes) = replay_output("not json\n\n[1,2]\n{\"method\": 5}\n", true);
    assert!(events.is_empty() && writes.is_empty());
}

#[test]
fn the_turn_refuses_what_this_driver_does_not_honor() {
    assert!(Turn::parse(r#"{"threadId":"t","text":"hi","toolScope":{}}"#).is_err());
    assert!(Turn::parse(r#"{"threadId":"t","text":"hi","botId":"b"}"#).is_err());
    assert!(Turn::parse("[]").is_err());
    let turn = Turn::parse(r#"{"threadId":"t","text":"hi","model":"gpt-5","approvalMode":"ask"}"#)
        .expect("a plain turn");
    assert_eq!(
        (turn.thread_id.as_str(), turn.model.as_deref()),
        ("t", Some("gpt-5"))
    );
}

#[test]
fn the_settings_refuse_other_sign_in_modes() {
    for key in ["authMode", "managed", "endpoint"] {
        assert!(
            Config::parse(&json!({key: "x"}).to_string()).is_err(),
            "{key}"
        );
    }
    let config = Config::parse(r#"{"cli":"codex","fullAuto":true}"#).expect("settings");
    assert!(config.full_auto);
}

#[test]
fn approval_levels_map_to_codex_policies_and_custom_is_refused() {
    assert_eq!(
        args::named_approval("ask").expect("ask").thread["approvalPolicy"],
        "on-request"
    );
    assert_eq!(
        args::named_approval("auto").expect("auto").thread["approvalsReviewer"],
        "auto_review"
    );
    assert_eq!(
        args::named_approval("full").expect("full").thread["sandbox"],
        "danger-full-access"
    );
    assert!(args::named_approval("custom").is_err());
}

#[test]
fn a_looser_resolved_sandbox_is_refused() {
    let ask = args::named_approval("ask").expect("ask");
    assert!(
        args::with_resolved_sandbox(
            ask.clone(),
            &json!({"sandbox": {"type": "dangerFullAccess"}})
        )
        .is_err()
    );
    assert!(args::with_resolved_sandbox(ask.clone(), &json!({})).is_err());
    let stricter = args::with_resolved_sandbox(ask, &json!({"sandbox": {"type": "readOnly"}}))
        .expect("stricter");
    assert_eq!(stricter.turn["sandboxPolicy"]["type"], "readOnly");
}

#[test]
fn providers_outside_the_known_three_are_refused() {
    assert!(args::selected_provider_args(Some("openai::gpt-5")).is_ok());
    assert!(args::selected_provider_args(Some("evil::gpt-5")).is_err());
}

#[test]
fn errors_are_classified_as_node_does() {
    let rate = errors::classify("HTTP 503: service unavailable", None);
    assert!(rate.transient);
    let blocked = errors::classify("This task was blocked by our safety systems.", None);
    assert_eq!(
        (blocked.transient, blocked.reason),
        (false, "provider_safety")
    );
    assert!(errors::needs_auth("HTTP 401 unauthorized"));
    assert!(!errors::needs_auth("all fine"));
}

#[test]
fn a_usage_limit_message_names_when_it_resets() {
    let said = "You've hit your usage limit. Please try again at 5:23 PM.";
    let with_reset = errors::user_error(said, Route::Own, None, true);
    assert!(with_reset.starts_with("Your ChatGPT account (used by Codex) reached its Codex usage limit. This is OpenAI's limit, not your MausBot plan. It resets at 5:23 PM ("));
    let without = errors::user_error("You've hit your usage limit.", Route::Own, None, false);
    assert!(without.ends_with(
        "Manage your Codex usage in ChatGPT, or switch this bot to another AI until it resets."
    ));
}

#[test]
fn a_reset_time_that_javascript_would_roll_over_is_not_read() {
    let now = 1_800_000_000_000;
    assert!(errors::limit_resets_at("usage limit. try again at 5:99 PM.", now).is_none());
    assert!(
        errors::limit_resets_at("usage limit. try again at Feb 31st, 2027 5:23 PM.", now).is_none()
    );
    assert!(
        errors::limit_resets_at("usage limit. try again at Feb 3rd, 2027 5:23 PM.", now).is_some()
    );
}
