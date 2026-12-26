use super::{Config, Driver, Host, Sink, Timing, Turn, args, errors, replay_output};
use crate::engine::claude_invocation::Entries;
use errors::Route;
use serde_json::{Value, json};
use std::sync::Arc;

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
    let selection = args::decode_selection(Some("openai::gpt-5+priority"));
    assert_eq!(selection.provider.as_deref(), Some("openai"));
    assert_eq!(selection.model.as_deref(), Some("gpt-5+priority"));
    assert_eq!(selection.service_tier, None);
    assert_eq!(
        args::selected_provider_args(Some("openai::gpt-5")).unwrap(),
        ["-c", r#"model_provider="openai""#]
    );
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

/// A driver whose `codex` is a script that fails at once with a passing server error.
fn failing_driver(home: &std::path::Path) -> Driver {
    use std::os::unix::fs::PermissionsExt;
    let cli = home.join("codex");
    std::fs::write(
        &cli,
        "#!/bin/sh\necho 'HTTP 503: service unavailable' >&2\nexit 1\n",
    )
    .expect("script");
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).expect("mode");
    let env = [
        ("HOME", home.to_str().expect("path")),
        ("PATH", "/usr/bin:/bin"),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value.to_owned()))
    .collect();
    Driver::new(
        Host {
            instance_id: "codex".into(),
            data_dir: home.join("data"),
            home: home.to_owned(),
            env,
            instance_env: Entries::default(),
            augmented_path: "/usr/bin:/bin".into(),
            engine_tag: None,
            version: "test".into(),
            notice_plan: true,
            team_cloud: false,
            timing: Timing {
                retry_scale: 0.001,
                ..Timing::default()
            },
        },
        Config {
            cli: cli.to_str().expect("path").to_owned(),
            full_auto: false,
        },
    )
}

fn turn(thread: &str) -> Turn {
    Turn::parse(&json!({"threadId": thread, "text": "hi"}).to_string()).expect("turn")
}

#[tokio::test]
async fn two_turns_sent_at_once_on_one_thread_do_not_both_start() {
    let home = tempfile::tempdir().expect("home");
    let driver = failing_driver(home.path());
    let sink: Sink = Arc::new(|_| {});
    let (one, two) = tokio::join!(
        driver.send_turn(turn("t"), sink.clone()),
        driver.send_turn(turn("t"), sink.clone())
    );
    assert!(one.is_ok() != two.is_ok(), "exactly one of them starts");
    one.or(two)
        .unwrap_or_else(|refusal| panic!("{refusal}"))
        .join()
        .await;
    assert!(driver.running().is_empty());
    assert!(driver.send_turn(turn("t"), sink).await.is_ok());
}

#[tokio::test]
async fn a_turn_whose_handle_was_dropped_still_retries_and_ends() {
    let home = tempfile::tempdir().expect("home");
    let driver = failing_driver(home.path());
    let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    let sink: Sink = Arc::new(move |event| drop(tx.send(event)));
    drop(
        driver
            .send_turn(turn("t"), sink)
            .await
            .unwrap_or_else(|refusal| panic!("{refusal}")),
    );
    let ended = async {
        let mut retries = 0;
        while let Some(event) = events.recv().await {
            match event["type"].as_str() {
                Some("turn.retrying") => retries += 1,
                Some("turn.completed") => return retries,
                _ => {}
            }
        }
        panic!("the turn ended without its last event");
    };
    let retries = tokio::time::timeout(std::time::Duration::from_secs(30), ended)
        .await
        .expect("the turn ends");
    assert_eq!(retries, 2);
}

fn watched_core(mark: &'static str, launched: &'static str, attempt: u32) -> super::core::Core {
    let mut core = super::core::Core::new(
        Route::Own,
        None,
        "ask",
        std::time::Duration::from_secs(10),
        true,
        Box::new(|| "id".into()),
    );
    core.codex_thread_id = Some("thread".into());
    core.codex_turn_id = Some("turn".into());
    core.login = Some(super::core::LoginWatch {
        mark: Arc::new(move || Some(mark.to_owned())),
        launched: Some(launched.to_owned()),
        attempt,
        max_attempts: 3,
        race_retried: false,
    });
    core
}

fn error_line(message: &str) -> String {
    json!({"method": "error", "params": {"threadId": "thread", "turnId": "turn", "error": {"message": message}}}).to_string()
}

#[test]
fn a_login_rewritten_since_launch_is_retried_once_and_not_reported() {
    let mut core = watched_core("new", "old", 0);
    core.on_line(
        &error_line("unexpected status 401 Unauthorized: access token could not be refreshed"),
        std::time::Instant::now(),
    );
    assert!(core.relaunch_request.is_some());
    assert!(core.effects.is_empty());
    assert!(core.abandoned);
    core.relaunch_request = None;
    core.abandoned = false;
    core.on_line(
        &error_line("unexpected status 401 Unauthorized: access token could not be refreshed"),
        std::time::Instant::now(),
    );
    assert!(core.relaunch_request.is_none(), "only once");
    assert_eq!(core.effects.len(), 1);
}

#[test]
fn a_refused_login_that_did_not_change_is_reported_as_expired() {
    let mut core = watched_core("same", "same", 0);
    core.on_line(
        &error_line("unexpected status 401 Unauthorized: access token could not be refreshed"),
        std::time::Instant::now(),
    );
    assert!(core.relaunch_request.is_none());
    let [super::core::Effect::Emit(fields)] = &core.effects[..] else {
        panic!("one notice");
    };
    assert_eq!(fields["setup"], true);
    assert!(
        fields["message"]
            .as_str()
            .expect("message")
            .starts_with("Codex's ChatGPT sign-in has expired.")
    );
}

#[test]
fn the_last_attempt_is_never_retried_for_a_login_race() {
    let mut core = watched_core("new", "old", 2);
    core.on_line(
        &error_line("Missing bearer or basic authentication in header"),
        std::time::Instant::now(),
    );
    assert!(core.relaunch_request.is_none());
}

#[test]
fn a_turn_names_its_own_stdio_servers_or_is_refused() {
    let turn = |integrations: Value| {
        Turn::parse(
            &json!({"threadId": "t", "text": "x", "integrations": integrations}).to_string(),
        )
    };
    let parsed =
        turn(json!({"custom": {"notes": {"command": "run", "args": ["a"], "env": {"K": "v"}}}}))
            .expect("a stdio server");
    assert_eq!(parsed.custom_mcp.len(), 1);
    for refused in [
        json!({"composio": {"command": "x", "args": [], "env": {}}}),
        json!({"custom": {"web": {"url": "https://example.test", "headers": {}}}}),
        json!({"custom": {"7": {"command": "x", "args": [], "env": {}}}}),
        json!({"custom": {"has space": {"command": "x", "args": [], "env": {}}}}),
        json!({"custom": {"a": {"command": "x", "args": [1], "env": {}}}}),
        json!({"custom": {"a": {"command": "x", "args": [], "env": {"K": 1}}}}),
    ] {
        assert!(turn(refused.clone()).is_err(), "{refused}");
    }
    assert!(
        Turn::parse(&json!({"threadId": "t", "text": "x", "toolScope": ["a"]}).to_string())
            .is_err()
    );
}
